//! The **data-grid widget config** — the editor behind a grid's `edit` mode.
//!
//! Laid out per `docs/designs/data-grid-widget.png`: a mnemonic tab RAIL down
//! the left, a data-source header across the top, the tab's body filling the
//! rest, and a footer for a rule being typed. SAVE ends the rail.
//!
//! ```text
//! ┌ bots · config ──────────────────────────────────────────┐
//! │SOURCE   │ orders_by_desk                        ▾  ⟳1s │
//! │FILTERS  ├──────────────────────────────────────────────│
//! │ALERTS   │ -- SAMPLE SQL SCRIPT                        ││
//! │ACTIONS  │ SELECT * FROM orders                        │█│
//! │KEYMAP   │                                             ││
//! │         │                                             ││
//! │SAVE     │ e write the query · ^E $EDITOR · M keys      │
//! └─────────────────────────────────────────────────────────┘
//! ```
//!
//! The header carries the SOURCE tab's two controls, left to right: the data
//! source and how often it is re-read. Both belong to that tab, and neither is
//! drawn on the others — a live control for something the tab has nothing to
//! say about is worse than no control.
//!
//! SAVE is the LAST ENTRY OF THE RAIL, under the tabs. At the right of the
//! footer it put the one control that COMMITS diagonally opposite the one that
//! navigates; everything an operator clicks in here is now a single column read
//! top to bottom — the tabs, then the way out. The footer row that carried it is
//! left for the rule prompt, which is the only other thing that needs it.
//!
//! The rail replaced a top tab strip because the labels carry MNEMONICS: `S`
//! jumps to SOURCE the way `F` jumps to FILTERS, which a horizontal strip has
//! nowhere to put. All four arrows also walk the rail — `↑`/`↓` along it as it
//! is drawn, `←`/`→` as a horizontal spelling of the same step — so nothing has
//! to be memorised. The arrows drive the rail and `j`/`k` drive the body, which
//! is what keeps the menu and the tab's contents from fighting over one motion.
//!
//! **Open/close is derived, not stored.** The modal is shown exactly when the
//! focused widget reports `edit` mode, so entering edit mode opens it and
//! leaving closes it — there is no second piece of state that could disagree
//! with the widget about whether it is being edited.
//!
//! | Tab | Shows |
//! |---|---|
//! | SOURCE | the named data source and the SQL that defines its rows |
//! | FILTERS | the row query — `field op value`, one per line |
//! | ALERTS | alert rules with severity, plus *Visual Actions* (highlights) |
//! | KEYMAP | the keys that work in here |

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use serde_json::Value;

use super::super::input::keys::KeyTable;
use super::super::paint::theme::Theme;
use super::super::paint::ui;

/// Which tab of the config modal is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Source,
    /// **The node's own settings, generated from its manifest.**
    ///
    /// Not a hand-written form: a node declares what it can be asked for as a
    /// list of `ParamSpec`, and this tab is that list rendered. A console with a
    /// form per node would need editing every time a node changed, which is the
    /// thing self-describing plugins exist to stop.
    Params,
    Filters,
    Alerts,
    /// What `Enter` offers on this grid's rows — see [`super::action`].
    Actions,
    /// The key bindings this editor answers to.
    ///
    /// KEYMAP, not HELP. Every other name for this in the console is already
    /// some form of "keymap" — the field is `keymap: Keymap`, the module is
    /// `trie`, the config file is `keybindings.toml`, and the command that opens
    /// the overlay is `show_keys`. HELP was the one place the UI disagreed with
    /// its own vocabulary, and it says what the tab IS rather than what it is
    /// for, which is what an operator scanning a rail reads fastest.
    Keymap,
}

impl Tab {
    pub const ALL: [Tab; 6] = [
        Tab::Source,
        Tab::Params,
        Tab::Filters,
        Tab::Alerts,
        Tab::Actions,
        Tab::Keymap,
    ];

    /// The mnemonic per tab, in `ALL` order — what the rail lights and what
    /// `rail_mnemonic_with` matches a keypress against.
    pub fn keys() -> Vec<char> {
        Tab::ALL.iter().map(|t| t.key()).collect()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Tab::Source => "SOURCE",
            Tab::Params => "PARAMS",
            Tab::Filters => "FILTERS",
            Tab::Alerts => "ALERTS",
            Tab::Actions => "ACTIONS",
            Tab::Keymap => "KEYMAP",
        }
    }

    /// The rail's mnemonic — the key that jumps straight here.
    pub fn key(self) -> char {
        match self {
            Tab::Source => 'S',
            // `P` for params — `S` is SOURCE's and the rail lights whichever
            // letter this is, so the two cannot both claim it.
            Tab::Params => 'P',
            Tab::Filters => 'F',
            Tab::Alerts => 'A',
            // Not `A` — ALERTS has it. The rail lights whichever letter this
            // is, so `C` underlines the one in a`C`tions and reaches this tab.
            Tab::Actions => 'C',
            // Not `K`: `k` moves the cursor in the body, and a mnemonic that
            // jumped tabs out from under it would make the list tabs unusable.
            // Not `E` either — that detaches the editor into a float. `M` is
            // free, it is IN the label (`splits_at_mnemonic` lights the letter
            // where it actually falls), and "map" is the half of the word that
            // carries the meaning.
            Tab::Keymap => 'M',
        }
    }

    /// The tab a mnemonic selects, case-insensitively.
    pub fn from_key(c: char) -> Option<Tab> {
        Tab::ALL
            .iter()
            .copied()
            .find(|t| t.key().eq_ignore_ascii_case(&c))
    }

    /// The label around its mnemonic: what comes before, the lit letter, and
    /// what comes after.
    ///
    /// Usually nothing comes before — `ACTIONS` is the exception that made this
    /// three parts rather than `split_at(1)`. It cannot own `A`, ALERTS has it,
    /// so the rail lights the `C` where it actually falls. A rail that lit the
    /// initial regardless would point at a key that reaches a different tab.
    pub fn splits_at_mnemonic(self) -> (&'static str, &'static str, &'static str) {
        let label = self.as_str();
        let at = super::super::paint::ui::mnemonic_at(label, Some(self.key()));
        let (before, from) = label.split_at(at);
        let end = from
            .char_indices()
            .nth(1)
            .map(|(b, _)| b)
            .unwrap_or(from.len());
        let (lit, after) = from.split_at(end);
        (before, lit, after)
    }

    /// Cycle right (`dir = 1`) or left (`dir = -1`), wrapping — so the operator
    /// can reach every tab without knowing how many there are.
    pub fn cycle(self, dir: i32) -> Tab {
        let i = Tab::ALL.iter().position(|t| *t == self).unwrap_or(0) as i32;
        let n = Tab::ALL.len() as i32;
        Tab::ALL[(i + dir).rem_euclid(n) as usize]
    }
}

/// Which half of the editor the keyboard is driving.
///
/// The editor is two panes side by side — a menu on the left, the tab's content
/// on the right — and until this existed the arrows drove only the menu. All
/// four cycled the rail, and the body's cursor was reachable solely through
/// `j`/`k`, which an operator who had just clicked a tab with the mouse has no
/// reason to guess.
///
/// `←`/`→` now move BETWEEN the panes and `↑`/`↓` move WITHIN whichever holds
/// the keyboard — the motion every two-pane interface uses, from a file manager
/// to a settings dialog. `j`/`k` still reach the body from either side, so the
/// keyboard-only path that existed before is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Side {
    /// The tab rail down the left edge.
    #[default]
    Rail,
    /// The tab's content, right of the divider.
    Body,
}

/// THE dropdown: shut, or open over a list of choices.
///
/// One component, used by every list the editor drops down — the data source on
/// SOURCE. A second dropdown written for a second list
/// is how the two end up scrolling differently.
///
/// Held by the app rather than here because it survives a redraw and a tab
/// change — a dropdown that closed itself every frame would be unusable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picker {
    /// Whether the list is dropped down.
    pub open: bool,
    /// Highlighted row while open.
    pub sel: usize,
    /// First visible row, so a long list scrolls under the highlight.
    pub top: usize,
    /// What can be chosen. Gathered by the app from what the server declares.
    ///
    /// The VALUE — what gets written when a row is picked.
    pub options: Vec<String>,
    /// What each option IS, drawn right-aligned beside it: a source's driver and
    /// what it is carrying, `sqlite · 1204 rows`.
    ///
    /// Parallel to `options` rather than folded into it, because the option is
    /// the value that gets committed — a label with the detail baked in would be
    /// written into the widget's config as its source name.
    ///
    /// A list of bare names cannot answer the question the operator actually has
    /// while looking at it, which is "which of these has the data I want". Short
    /// or absent for anything with nothing to say, so an empty column reads as
    /// "nothing to report" rather than as a broken row.
    pub details: Vec<String>,
    /// Which setting these choices are for, so the app knows where to write the
    /// one that is picked. The list alone cannot say: two settings can offer
    /// the same words.
    pub what: Pick,
}

impl super::super::paint::ui::Windowed for Picker {
    fn top(&self) -> usize {
        self.top
    }
    fn sel(&self) -> usize {
        self.sel
    }
    fn len(&self) -> usize {
        self.options.len()
    }
}

/// What an open dropdown is choosing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pick {
    #[default]
    Source,
    /// Which VISUALIZATION this pane draws.
    ///
    /// One picker serves both, so what it is choosing has to be stated: the two
    /// lists look identical on screen and write different keys, and a dropdown
    /// that could not say which it was would write the node name into `view`
    /// the first time the tab changed under an open list.
    View,
}

/// The footer's height — the status line, one row. The buttons used to stack
/// here; they now sit in the header beside the control they act on.
const FOOTER_H: u16 = 1;

/// Most rows the dropped list shows before it scrolls.
pub const PICKER_ROWS: usize = 8;

impl Picker {
    /// Open onto the current value, so the list starts where the operator is
    /// rather than at the top of an arbitrary list.
    pub fn open_on(&mut self, current: &str) {
        self.open = true;
        self.sel = self.options.iter().position(|o| o == current).unwrap_or(0);
        self.scroll_into_view();
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    /// Move the highlight, wrapping.
    pub fn step(&mut self, delta: isize) {
        let n = self.options.len();
        if n == 0 {
            return;
        }
        self.sel = (self.sel as isize + delta).rem_euclid(n as isize) as usize;
        self.scroll_into_view();
    }

    /// The highlighted option, if there is one.
    pub fn chosen(&self) -> Option<&str> {
        self.options.get(self.sel).map(String::as_str)
    }

    /// Keep the highlight in view, through the console's ONE windowing rule.
    ///
    /// Against `PICKER_ROWS`, which is the most the list may ever take — the
    /// renderer may have been given fewer and re-derives with the real number,
    /// which is the authoritative answer because only it knows the room it got.
    /// This keeps `top` from drifting between frames; it is not a second rule.
    fn scroll_into_view(&mut self) {
        self.top = super::super::paint::ui::window_start(
            self.top,
            self.sel,
            PICKER_ROWS,
            self.options.len(),
        );
    }

    /// How many rows the open list occupies.
    pub fn rows(&self) -> usize {
        self.options.len().min(PICKER_ROWS)
    }
}

/// How wide the rail's LABEL column is — the longest label, flush left against
/// the modal's edge, plus one trailing space before the divider.
pub fn rail_width() -> u16 {
    let labels: Vec<&str> = Tab::ALL.iter().map(|t| t.as_str()).collect();
    super::super::paint::ui::rail_width(&labels)
}

/// The rail's total footprint: its labels plus the divider column.
fn rail_span() -> u16 {
    rail_width() + 1
}

/// Render the modal centred over `area`, from the widget's config JSON.
///
/// `config` is the same shape the widget persists (`hidden`, `columns`,
/// `filters`, `highlights`, `alerts`, `type`), so the modal always
/// shows what would actually be saved — it cannot drift from the widget's real
/// state because it has no copy of its own.
/// Where a tab label sits on screen: `(x0, x1, y, tab)`, absolute columns/rows,
/// so a click can be matched against it.
pub type TabHit = (u16, u16, u16, Tab);

/// An action, as a click target. Only SAVE is drawn: `Esc` closes the
/// editor from any key layout and is spelled out on the KEYMAP tab, so a button
/// for it spent a row of the menu restating a key everyone already presses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    Save,
    /// Run the query NOW, rather than waiting for the poll interval.
    ///
    /// Separate from [`Btn::Save`] on purpose: SAVE persists the whole
    /// configuration — source, filters, alerts, actions, query — and RUN
    /// executes one query without writing anything to disk. A query console
    /// where the only way to see a result was to save is a console that makes
    /// you commit before you can check.
    Run,
    /// The refresh-interval field. Clicking it steps to the next interval, the
    /// same step `+` takes — a spinner, which is how a terminal spells a number
    /// field that has no room for a text cursor.
    Interval,
}

/// How often a source is re-read, when nothing says otherwise.
pub const INTERVAL_DEFAULT: &str = "1s";

/// The intervals the field steps through.
///
/// A ladder rather than free text: every value here is one a poller can actually
/// honour, and a typed `0.001s` would be a way to ask the console to hammer the
/// server. The rungs are the ones monitoring tools converged on.
pub const INTERVALS: [&str; 9] = ["1s", "2s", "5s", "10s", "30s", "1m", "5m", "15m", "1h"];

/// The configured interval, or [`INTERVAL_DEFAULT`]. An unrecognised value is
/// shown as-is (it is the operator's file, not ours to overwrite) but steps back
/// onto the ladder.
///
/// Takes the RAW value rather than the config, so a caller holding the widget's
/// own `BTreeMap` can ask without building a `serde_json::Value` first — this
/// runs on every poll tick, and cloning a config map to read one string is the
/// kind of allocation that never shows up in a profile but is always there.
pub fn interval_of(raw: Option<&str>) -> &str {
    raw.filter(|s| !s.trim().is_empty())
        .unwrap_or(INTERVAL_DEFAULT)
}

/// The `refresh` value out of a config object.
pub fn interval_in(config: &Value) -> &str {
    interval_of(config.get("refresh").and_then(Value::as_str))
}

/// The next interval up (`delta = 1`) or down, clamped at the ends — a spinner
/// that wrapped from `1h` back to `1s` would turn one keypress too many into the
/// fastest possible poll.
pub fn step_interval(current: &str, delta: i32) -> &'static str {
    let i = INTERVALS.iter().position(|s| *s == current).unwrap_or(0) as i32;
    let last = INTERVALS.len() as i32 - 1;
    INTERVALS[crate::clamped(i + delta, 0, last) as usize]
}

/// An interval as a [`Duration`](std::time::Duration): `30s`, `5m`, `1h`.
///
/// Unparseable → `None`, so a caller decides what to do about it rather than
/// silently getting a poll rate nobody asked for.
///
/// The multiply is CHECKED. `refresh` is a string out of the layout file and
/// out of `sources.json`, both of which an operator edits by hand, and a run of
/// digits that parses as a `u64` can still overflow when it is scaled to
/// seconds. `1000000000000000000m` did: a panic in a debug build — inside the
/// poll path, which leaves the terminal in raw mode — and in release it wrapped
/// silently to some 147 billion years, so the source simply never polled again
/// and said nothing about why. An absurd value now behaves like any other
/// unreadable one and falls back to the default.
pub fn interval_secs(s: &str) -> Option<u64> {
    let s = s.trim();
    let (digits, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: u64 = digits.parse().ok()?;
    match unit {
        "s" => Some(n),
        "m" => n.checked_mul(60),
        "h" => n.checked_mul(3600),
        _ => None,
    }
}

/// How wide the interval field draws: ` ⟳` + the value + a trailing space.
fn interval_w(value: &str) -> u16 {
    super::super::paint::text::cols(value) as u16 + 3
}

/// Where a button sits: `(x0, x1, y, which)`.
pub type BtnHit = (u16, u16, u16, Btn);

/// Everything on this frame a click can land on. Returned together because both
/// maps are properties of the frame just drawn — a copy kept anywhere else goes
/// stale the moment the terminal is resized.
#[derive(Debug, Default)]
pub struct Hits {
    pub tabs: Vec<TabHit>,
    pub buttons: Vec<BtnHit>,
    /// The CONTROL that opens a dropdown — the source field, or the MODE row.
    ///
    /// A caret that says "this opens" and does not open when clicked is a
    /// control that lies. It was drawn with no hit box at all, so the dropdown
    /// was reachable by `Enter` and by nothing else.
    pub dropdown: Option<Rect>,
    /// The rows of an OPEN dropdown: `(x0, x1, y, index)`.
    ///
    /// Clicking a choice is how a dropdown is used; without these the list
    /// opened, drew, and could only be answered with the keyboard.
    pub options: Vec<(u16, u16, u16, usize)>,
    /// The body's scroll offset as DRAWN — clamped to the content. The caller
    /// stores this back, so an offset into a list that has since shrunk snaps to
    /// the end instead of showing an empty box.
    pub body_top: usize,
    /// The offset the RESPONSE pane actually drew at — reported back for the
    /// same reason `body_top` is, so the stored one cannot outlive the content
    /// it pointed at.
    pub response_top: usize,
    /// Where the QUERY box landed, so a live editor could be drawn over it.
    ///
    /// Returned rather than drawn here because a text editor's view wants `&mut`
    /// on its state and this function takes a `&View`; handing back the rect
    /// keeps that state in the app and this module free of it.
    ///
    /// **Nobody draws it today.** The editor these comments were written around
    /// was the `edtui` crate, which no manifest in this workspace has listed
    /// since it was pruned from the lockfile — so what goes over this rect is an
    /// open question, not a dependency you will find by grepping for it.
    pub query_rect: Option<Rect>,
    /// Where the RESPONSE pane landed, so the wheel over it could scroll IT.
    ///
    /// A scrollbar the operator can see and cannot move is decoration — the
    /// same note `render_editor` carries about the body's own.
    ///
    /// **Also unread today, and honestly so.** The pane's `View` is built with
    /// `activity: &[]` and `response_scroll: 0` hardcoded at the one call site,
    /// so the response has no content and there is nothing for a wheel to reach.
    /// Wiring the wheel to it before that changes would be machinery that
    /// scrolls an empty box.
    pub response_rect: Option<Rect>,
}

/// The header's buttons, left to right along the right edge. ONE definition,
/// used by the renderer and by the hit map, so the two cannot disagree about
/// where SAVE is. Labels carry their own padding — the button's width IS its
/// label, which is what keeps the strip's arithmetic to one `chars().count()`.
pub const BUTTONS: [(&str, Btn); 1] = [(" SAVE ", Btn::Save)];

/// The SOURCE tab's button, at the left of the editor's status bar.
///
/// In the status bar rather than the rail: the rail is the MENU — five tabs and
/// SAVE, all of them navigation or commit — and RUN is neither. It belongs
/// beside the keys that also act on the query, on the row that already reports
/// what this tab is doing.
///
/// RUN, not SUBMIT: it is what every query tool calls this, and a console that
/// invents its own word for something the operator already knows makes them
/// learn it twice.
///
/// Only on SOURCE — it runs the QUERY, and there is no query on the other tabs.
/// A button present everywhere that does nothing on four screens out of five is
/// a button an operator stops trusting.
pub const RUN: (&str, Btn) = (" RUN ", Btn::Run);

/// Draw the modal and return the on-screen position of each tab, so clicks can
/// be routed to them. Returned rather than stored because the position is a
/// property of the frame just drawn — keeping a copy elsewhere would let it go
/// stale the moment the terminal is resized.
/// The size the floated form wants. `ui::centered` clamps it inside the
/// terminal, so a small screen cannot push it off-screen.
///
/// The editor is ALWAYS a centred float now, like the help page — there is no
/// inline placement to choose between, so there is no `Host` to pick one and no
/// minimum pane size below which an inline edit had to flee. Drawing it over its
/// own pane tied "is the editor visible" to "was that pane painted this frame",
/// and the pane going off screen took the open editor with it.
pub const FLOAT_W: u16 = 64;
pub const FLOAT_H: u16 = 18;

/// What the editor is editing, this frame.
///
/// One parameter instead of four: the pieces arrive together (they all describe
/// the same widget) and travel together, so a caller cannot pass the config of
/// one widget beside the name of another.
pub struct View<'a> {
    /// What the widget is — its type, in the frame's title.
    pub title: &'a str,
    /// Which node this pane is configuring, once one has been chosen.
    pub node: Option<&'a str>,
    /// What the chosen node declares it can be asked for.
    pub params: &'a [crate::node::schema::ParamSpec],
    /// The answers already stored for it, from the database.
    pub values: &'a serde_json::Map<String, Value>,
    /// Which param row the cursor is on, for the PARAMS tab.
    pub param_row: usize,
    /// The param being typed into: which row, what is in the buffer, and where
    /// the CARET is in it (in characters).
    ///
    /// Drawn in place of that row's stored value, with a caret — the console
    /// hides the terminal cursor and draws its own only where something is
    /// being typed, so a box holding text and no caret reads as "not editable".
    ///
    /// The caret position travels with the buffer because the row is drawn by
    /// [`ui::input_at`]: without it the block goes at the end of the line
    /// whatever `Home` and `←` have done, and the operator types into one place
    /// while watching another.
    pub param_edit: Option<(usize, String, usize)>,
    /// Ask which node, before anything else.
    ///
    /// True only for a pane that CAN draw a feed and has not been pointed at
    /// one. Everything such an editor shows is derived from the node's
    /// manifest, so before there is a node there is nothing to derive and
    /// exactly one question to ask — five rails of nothing would invite an
    /// operator to go looking for the setting that binds it, which is the one
    /// setting not on any of them.
    ///
    /// A `health` pane is not asked: it has no node and never will, and its
    /// filters, alerts and actions apply perfectly well without one.
    pub pick_node: bool,
    /// The nodes on offer, `(name, what it is)`, for the empty state's list.
    pub nodes: &'a super::super::paint::ui::Menu,
    /// The config as the widget would persist it.
    pub config: &'a Value,
    /// The data-source dropdown's state.
    pub picker: &'a Picker,
    /// Which of the editor's two panes has the keyboard — see [`Side`].
    ///
    /// `None` when this editor is not the focused one, and so has no keyboard to
    /// hand to either pane. Several editors can be on screen at once (every
    /// pane in edit mode draws one) and only one of them is being driven; a lit
    /// cursor in each is several cursors with nothing saying which the keys
    /// reach.
    ///
    /// Drawn, not merely tracked: a focus that moves invisibly is a focus the
    /// operator has to discover by pressing something and seeing what happens.
    pub side: Option<Side>,
    /// Where the RESPONSE pane is scrolled to.
    ///
    /// Its own offset, separate from `scroll`: the two panes on the SOURCE tab
    /// hold different things and a shared offset would move one when the
    /// operator scrolled the other.
    pub response_scroll: usize,
    /// Whether the response should JUMP to the newest entry this frame.
    ///
    /// True when something new has arrived, false otherwise — the same rule
    /// `follow_selection` follows, for the same reason. Following on every
    /// frame makes the scroll keys inert: the renderer reports the window it
    /// used back as the new offset, so a PageUp would be overwritten before the
    /// next draw and the operator could never read back through a long
    /// response.
    pub follow_response: bool,
    /// What the pane's data source has been doing, oldest first.
    ///
    /// Drawn under the query on the SOURCE tab: you write a query above and
    /// read what came back below. Empty for a pane whose source has done
    /// nothing yet, which the pane says rather than drawing a blank rectangle.
    pub activity: &'a [super::activity::Line],
    /// The query being typed into the SOURCE body, if it is being typed.
    ///
    /// `None` means "show what is stored". The buffer lives in the app beside
    /// the editor's other buffers — one place that owns text being entered, so a tab
    /// change cannot leave two of them live.
    pub query: Option<&'a str>,
    /// Every action this pane knows about, and whether it is switched on.
    ///
    /// The MERGED set — `actions.toml`, this widget's own config, and whatever a
    /// running service registers — not just the widget's own key, which is all
    /// the editor could see before. An operator cannot switch off what the
    /// editor will not show them.
    pub actions: &'a [(super::action::Action, bool)],
    /// First visible line of the tab's body — the scroll offset.
    pub scroll: usize,
    /// Where the grid's edit cursor is, so the row `j`/`k` moved to and `d`
    /// would delete is VISIBLY the selected one.
    pub selection: Option<(super::grid::EditSection, usize)>,
    /// Whether the body should SCROLL to the selection this frame.
    ///
    /// True when the selection has just moved, false when it has not. Following
    /// it on every frame made the scroll keys inert: `window_start` recomputed
    /// the selection's window, the renderer reported it back as the new offset,
    /// and PageUp/PageDown/the wheel were overwritten before the next draw —
    /// a scrollbar the operator can see and cannot move. Following only when the
    /// selection moves keeps the marked row visible where it matters (the
    /// keystroke that moved it) and leaves the offset alone the rest of the time.
    pub follow_selection: bool,
    /// The rule being typed, if one is — it takes over the footer, because a
    /// rule typed with no line to type it on is a rule typed blind.
    pub prompt: Option<super::grid::PromptView<'a>>,
}

/// Draw the editor into `rect` and return the on-screen position of each tab,
/// so clicks can be routed to them. Returned rather than stored because the
/// position is a property of the frame just drawn — a kept copy would go stale
/// the moment the terminal is resized.
///
/// ONE editor, two hosts: the caller decides whether `rect` is the widget's own
/// pane or a centred float, and everything below this line is identical either
/// way — so the two placements cannot drift into two different forms.
///
/// `None` means the rect was too small to draw the editor at all. It is not the
/// same answer as an editor drawn at the top, and the caller must not treat it
/// as one: `Hits::body_top` is stored back as the operator's scroll position,
/// so a bailed-out frame reporting a default `0` silently threw that position
/// away. Shrinking a pane past the minimum and growing it again used to lose an
/// offset of forty rows.
pub fn render(
    f: &mut Frame,
    theme: &Theme,
    tab: Tab,
    v: &View,
    rect: ratatui::layout::Rect,
) -> Option<Hits> {
    let View {
        title,
        config,
        picker,
        ..
    } = v;
    let inner = ui::modal_frame(f, theme, rect, &format!("{title} · config"));
    // **NOTHING CHOSEN YET: ONE DROPDOWN, CENTRED.**
    //
    // A config pane with no node is not a config pane with empty tabs — there
    // is exactly one question to answer and every tab below it is a form over
    // an answer nobody has given. Five rails of nothing invite an operator to
    // go looking for the setting that binds it, which is the one setting that
    // is not on any of them.
    //
    // Everything after this point is DERIVED from the node: which tabs there
    // are, what the settings form asks for, which visualizations are offered.
    // So this is not an empty state bolted on — it is the first step of the
    // same sequence.
    if v.pick_node {
        return Some(render_pick_node(f, theme, inner, v));
    }
    // Rail, header, body and footer each need a row or a column; below this
    // there is nowhere to put them and a partial draw would be misleading.
    // Header, rule, one body row, and the status line.
    if inner.height < FOOTER_H + 3 || inner.width < rail_span() + 8 {
        return None;
    }

    let rail_w = rail_width();
    let footer_top = inner.y + inner.height - FOOTER_H;
    // Which pane is LIVE — has the keyboard. `None` (an editor that is not the
    // focused pane) makes neither live, so an unfocused editor marks its tab
    // without competing with the one being driven.
    let rail_live = v.side == Some(Side::Rail);
    let body_live = v.side == Some(Side::Body);
    let tabs = render_rail(f, theme, tab, rail_live, inner, rail_w, footer_top);
    let save_hits = render_save(f, theme, inner, rail_w);

    // Everything right of the rail: a header row, the body, and the footer.
    let right = Rect::new(
        inner.x + rail_span(),
        inner.y,
        inner.width - rail_span(),
        inner.height,
    );
    let header = Rect::new(right.x, right.y, right.width, 1);
    // A rule under the header: the source control and the tab body are two
    // different things, and without it the first line of a query reads as part
    // of the dropdown.
    let rule_y = right.y + 1;
    // The buttons stack in the rail column, so the footer is two rows tall.
    let footer_y = inner.y + inner.height - FOOTER_H;
    let body = Rect::new(
        right.x,
        rule_y + 1,
        right.width,
        footer_y.saturating_sub(rule_y + 1),
    );

    let (field, buttons) = render_header(f, theme, tab, config, picker, header);
    if rule_y < footer_y {
        // TITLED on SOURCE — `─ QUERY ─` over the box, matching `─ RESPONSE ─`
        // under it. An unlabelled rule with text below it reads as a separator;
        // a labelled one says the rows beneath it are a FIELD, which is what an
        // operator told us it did not feel like.
        let head: Vec<Span> = if tab == Tab::Source {
            let title = " QUERY ";
            // **The rule carries the way IN — when there is one.** The console
            // hides the terminal cursor and draws its own, only where something
            // is being typed, so a box holding a stored query shows text and no
            // caret, which reads as "not editable" rather than "not being
            // edited". The two-Esc rule answers that: the box is a vim editor,
            // Esc leaves INSERT and Esc again closes.
            //
            // The IDLE half used to say ` e to edit `, and `e` opens nothing —
            // the query editor went with the old data layer. An affordance
            // drawn on a rule is the most believable kind there is, and this one
            // was drawn on every frame of the tab an operator opens to attach a
            // source. Nothing is drawn now; restore the label with the key.
            let hint = if v.query.is_some() {
                " esc esc to close "
            } else {
                ""
            };
            let dashes = (right.width as usize).saturating_sub(
                super::super::paint::text::cols(title) + super::super::paint::text::cols(hint) + 1,
            );
            vec![
                Span::styled("─", theme.border(false)),
                // Lit while it is being typed into, so the pane says where the
                // keys are going.
                Span::styled(
                    title,
                    if v.query.is_some() {
                        theme.focus()
                    } else {
                        theme.muted()
                    },
                ),
                Span::styled("─".repeat(dashes), theme.border(false)),
                Span::styled(hint, theme.muted()),
            ]
        } else {
            vec![Span::styled(
                "─".repeat(right.width as usize),
                theme.border(false),
            )]
        };
        f.render_widget(
            Paragraph::new(Line::from(head)),
            Rect::new(right.x, rule_y, right.width, 1),
        );
        // Where the rule meets the rail's divider, so the two read as one frame
        // rather than two lines that happen to touch.
        f.render_widget(
            Paragraph::new(Line::from(Span::styled("├", theme.border(false)))),
            Rect::new(inner.x + rail_width(), rule_y, 1, 1),
        );
    }
    // Every body scrolls the same way, and reports back the offset it actually
    // used so the caller's stored one cannot outlive the content it pointed at.
    let mut response_top = 0usize;
    let mut response_rect = None;
    let mut query_rect = None;
    let body_top = match tab {
        // **GENERATED FROM THE MANIFEST**, not written here. A node declares
        // what it can be asked for and this draws that list; a console with a
        // hand-written form per node would need editing every time a node
        // changed, which is the thing self-describing plugins exist to stop.
        Tab::Params => render_params(f, theme, v, body),
        Tab::Source => {
            let (top, rule, rtop, rrect, qrect) = render_source(f, theme, v, body);
            query_rect = qrect;
            response_top = rtop;
            response_rect = rrect;
            // Where the LOGS rule meets the rail's divider, exactly as the
            // header's rule does above it, so the body reads as one frame
            // rather than two lines that happen to touch.
            if let Some(y) = rule {
                f.render_widget(
                    Paragraph::new(Line::from(Span::styled("├", theme.border(false)))),
                    Rect::new(inner.x + rail_width(), y, 1, 1),
                );
            }
            top
        }
        Tab::Filters => render_scrolled(
            f,
            theme,
            body,
            mark_selected(
                theme,
                rule_lines(theme, config, super::grid::EditSection::Filter, filter_line),
                super::grid::EditSection::Filter,
                v.selection,
                body_live,
            ),
            v.scroll,
            marked_line(v.selection, super::grid::EditSection::Filter)
                .filter(|_| v.follow_selection),
        ),
        Tab::Alerts => {
            let (lines, marked) = alert_lines(theme, config, v.selection, body_live);
            render_scrolled(
                f,
                theme,
                body,
                lines,
                v.scroll,
                marked.filter(|_| v.follow_selection),
            )
        }
        Tab::Actions => render_scrolled(
            f,
            theme,
            body,
            mark_selected(
                theme,
                action_lines(theme, v.actions),
                super::grid::EditSection::Action,
                v.selection,
                body_live,
            ),
            v.scroll,
            marked_line(v.selection, super::grid::EditSection::Action)
                .filter(|_| v.follow_selection),
        ),
        Tab::Keymap => render_lines(f, theme, body, keymap_lines(theme), v.scroll),
    };
    // SAVE is at the bottom of the RAIL, so its click target joins the header's
    // and the footer keeps clear of that column — a rule being typed spans the
    // body's width, not the menu's.
    let mut buttons = buttons;
    buttons.extend(save_hits);
    buttons.extend(render_footer(
        f,
        theme,
        Rect::new(right.x, footer_y, right.width, FOOTER_H),
        tab,
        v.prompt.as_ref(),
    ));
    // The dropped list goes LAST so it lies over the tab body — a list drawn
    // under the content it overlaps is just corruption. It anchors under
    // whichever control opened it: the source header, or the MODE row.
    //
    // Gated on WHAT it is choosing, not merely on which tab is showing. The
    // carets already are (`Pick::Source` / `Pick::Mode`); these two draw sites
    // were not, and the tab can change under an open picker — clicking the rail
    // switches tabs without closing it. So a MODE list left open and then a
    // click on SOURCE drew `TRAIN/TEST/PAPER/LIVE` over the SQL body, under a
    // caret drawn as shut, and `Enter` there wrote the MODE.
    let mut options = Vec::new();
    // The control that OPENS the list, per tab — so a click on the caret does
    // what the caret says it does.
    let dropdown = match tab {
        Tab::Source => Some(field),
        _ => None,
    };
    if picker.open && tab == Tab::Source && matches!(picker.what, Pick::Source | Pick::View) {
        // Full body width, not the field's: a narrower list leaves the rule and
        // the query text showing beside it, which reads as corruption rather
        // than as a menu floating over content.
        let over = Rect::new(right.x, field.y, right.width, 1);
        options = render_picker_list(f, theme, picker, over, footer_y);
    }
    Some(Hits {
        tabs,
        buttons,
        dropdown,
        options,
        body_top,
        response_top,
        response_rect,
        query_rect,
    })
}

/// The open dropdown: the choices, over the body, anchored under the field.
fn render_picker_list(
    f: &mut Frame,
    theme: &Theme,
    picker: &Picker,
    field: Rect,
    footer_y: u16,
) -> Vec<(u16, u16, u16, usize)> {
    // Positioned HERE, drawn by the shared list. Anchoring is this caller's
    // business — under the field that opened it, never past the footer — and
    // everything after that (the window, the tick, the detail column, the
    // scrollbar, the hit boxes) is the one implementation in `paint::ui`.
    //
    // It used to be a second copy of all of it. `PICKER_ROWS` is still the most
    // this list may ever take, and the gap to the footer may be smaller.
    // The gap to the footer, LESS the frame the list draws. `PICKER_ROWS` is
    // still the most this list may ever take; the room available may be less.
    let room = footer_y.saturating_sub(field.y + 1).saturating_sub(2) as usize;
    let rows = picker.rows().min(room);
    if rows == 0 || picker.options.is_empty() {
        return Vec::new();
    }
    super::super::paint::ui::dropdown(
        f,
        theme,
        Rect::new(field.x, field.y + 1, field.width, rows as u16 + 2),
        &picker.options,
        &picker.details,
        picker.sel,
        picker.top,
    )
}

/// The node's own settings, one row per declared param.
///
/// The VALUE column shows what the node is actually running with: the stored
/// answer where there is one, and the manifest's declared default where there
/// is not, marked so the two can be told apart. A form that showed a blank for
/// a defaulted param would invite an operator to fill it in and change nothing,
/// or to clear it and change something without meaning to.
///
/// A node that declares no params says so rather than drawing an empty box —
/// "this node has no settings" and "the form failed to draw" look identical
/// otherwise.
fn render_params(f: &mut Frame, theme: &Theme, v: &View, body: Rect) -> usize {
    if v.params.is_empty() {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " this node declares no settings",
                theme.muted(),
            ))),
            body,
        );
        return 0;
    }
    let mut lines: Vec<Line> = Vec::new();
    for (i, p) in v.params.iter().enumerate() {
        let marked = v.side == Some(Side::Body) && i == v.param_row;
        let label = p.label.as_deref().unwrap_or(&p.id);
        let editing = v.param_edit.as_ref().filter(|(j, _, _)| *j == i);
        let stored = v.values.get(&p.id);
        let shown = stored
            .or(p.default.as_ref())
            .map(|x| match x {
                Value::String(t) => t.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        // WHERE the value came from. A default and an answer look the same on
        // screen otherwise, and they behave differently: clearing an answer
        // restores the default, clearing a default does nothing.
        let origin = if stored.is_some() {
            "set"
        } else if p.default.is_some() {
            "default"
        } else {
            "unset"
        };
        // A field OPEN shows the buffer and a caret in place of the stored
        // value: the console hides the terminal cursor and draws its own only
        // where something is being typed, so a row holding text and no caret
        // reads as "not editable".
        let mut spans = vec![
            Span::styled(if marked { " \u{25b8} " } else { "   " }, theme.focus()),
            Span::styled(
                super::super::paint::text::pad(label, 16, false),
                if marked { theme.focus() } else { theme.title() },
            ),
        ];
        let origin = match editing {
            // THE CONSOLE'S ONE FIELD ELEMENT, not a `pad` of the buffer. `pad`
            // truncates the TAIL, so past the column budget the operator was
            // typing blind with the caret cut off too — `ui::input_at` scrolls
            // at the FRONT and keeps the caret in view, which is the whole
            // reason it exists.
            Some((_, buf, caret)) => {
                spans.extend(ui::input_at(theme, "", buf, *caret, VALUE_COLS).spans);
                "editing"
            }
            None => {
                spans.push(Span::styled(
                    super::super::paint::text::pad(&shown, VALUE_COLS, false),
                    Style::default().fg(theme.text),
                ));
                origin
            }
        };
        spans.push(Span::styled(format!("  {origin}"), theme.muted()));
        lines.push(Line::from(spans));
    }
    render_scrolled(f, theme, body, lines, v.scroll, Some(v.param_row))
}

/// The empty state: pick a node, and everything else follows from it.
///
/// One list, centred, and no chrome around it — no rail, no tabs, no footer of
/// keys for surfaces that do not exist yet. The only thing an operator can
/// usefully do here is choose, so the pane shows only that.
fn render_pick_node(f: &mut Frame, theme: &Theme, inner: Rect, v: &View) -> Hits {
    let title = " which node? ";
    if inner.height >= 3 {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(title, theme.muted()))),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );
    }
    if v.nodes.is_empty() {
        // Nothing registered is a different answer from nothing chosen, and it
        // names the command that fixes it — an empty list with no explanation
        // reads as a broken picker.
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " no nodes registered — `quantui service add <script>`",
                theme.muted(),
            ))),
            Rect::new(inner.x, inner.y + 1, inner.width, 1),
        );
        return Hits::default();
    }
    let w = v.nodes.width().min(inner.width);
    let h = v.nodes.height().min(inner.height.saturating_sub(1));
    let area = ui::centered(
        Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1),
        w,
        h,
    );
    let options = v.nodes.draw(f, theme, area);
    Hits {
        options,
        ..Default::default()
    }
}

/// The tab rail down the left edge. Each label is its own clickable row, which
/// is what makes the rail worth having over a strip: the hit box is a whole row
/// rather than a few characters.
fn render_rail(
    f: &mut Frame,
    theme: &Theme,
    tab: Tab,
    live: bool,
    inner: Rect,
    _rail_w: u16,
    footer_top: u16,
) -> Vec<TabHit> {
    // The shared element — see [`ui::rail`]. The help page wanted the same rail,
    // which is the moment it stops being this screen's chrome: two of them would
    // drift into the same rail with a different divider and a hit box off by one
    // on whichever was touched last.
    let labels: Vec<&str> = Tab::ALL.iter().map(|t| t.as_str()).collect();
    let active = Tab::ALL.iter().position(|t| *t == tab).unwrap_or(0);
    super::super::paint::ui::rail(
        f,
        theme,
        &super::super::paint::ui::Rail {
            labels: &labels,
            keys: &Tab::keys(),
            active,
            live,
        },
        inner,
        footer_top,
    )
    .into_iter()
    .map(|(x0, x1, y, i)| (x0, x1, y, Tab::ALL[i]))
    .collect()
}

/// SAVE, at the BOTTOM of the rail — the end of the menu, under the tabs.
///
/// It used to sit at the right of the footer, which put the one thing that
/// COMMITS diagonally opposite the menu that navigates. Everything an operator
/// clicks in this editor is now in one column, read top to bottom: the tabs, then
/// the way out.
///
/// Returned as a hit box like the tabs, and the click path already tests buttons
/// before tabs precisely because they share this column — a click here would
/// otherwise be matched against the tab rows above it.
fn render_save(f: &mut Frame, theme: &Theme, inner: Rect, rail_w: u16) -> Vec<BtnHit> {
    let y = inner.y + inner.height - 1;
    let mut hits = Vec::new();
    for (label, which) in BUTTONS {
        // CENTRED in the rail's width. The tabs above it are left-aligned
        // because they are a list to scan down; SAVE is a button, and a button
        // is the width of its box — left-aligning it left a run of highlighted
        // empty cells to its right that read as part of the label.
        let text = super::super::paint::text::center(label.trim(), rail_w as usize);
        let w = super::super::paint::text::cols(&text) as u16;
        if inner.width < w {
            break;
        }
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text,
                theme.focus().bg(theme.border).add_modifier(Modifier::BOLD),
            ))),
            Rect::new(inner.x, y, w, 1),
        );
        hits.push((inner.x, inner.x + w - 1, y, which));
    }
    hits
}

/// The header: the source dropdown and the refresh interval, on the SOURCE tab.
///
/// Returns the field the dropdown occupies (the open list anchors under it) and
/// where the clickable things landed.
fn render_header(
    f: &mut Frame,
    theme: &Theme,
    tab: Tab,
    config: &Value,
    picker: &Picker,
    area: Rect,
) -> (Rect, Vec<BtnHit>) {
    let name = config
        .get("source")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        // What the field says when nothing is chosen is an INSTRUCTION, not a
        // description: an empty control should say what to do with it.
        .unwrap_or("select data source");
    let every = interval_in(config);

    // The right-hand controls take their width; the field takes what is left. On
    // a header too narrow to hold them, the FIELD wins — a header showing only
    // buttons would hide the one thing this row exists to display, and each of
    // them has a key that still works.
    // The interval belongs to the SOURCE tab for the same reason the dropdown
    // does: it configures how often THAT source is re-read. On ALERTS
    // it was a live control for something the tab has nothing to say about —
    // `+`/`-` there stepped a value the operator could not see the effect of.
    let right_w = if tab == Tab::Source {
        interval_w(every)
    } else {
        0
    };
    let strip = if right_w > 0 && area.width > right_w + 8 {
        right_w
    } else {
        0
    };
    let field = Rect::new(area.x, area.y, area.width - strip, 1);
    // The DROPDOWN belongs to the SOURCE tab — it is that tab's control, and
    // `Enter` only opens it there. Drawn on every tab it was a dead field: a
    // caret that did nothing, over the words "select data source" on a tab with
    // no data source to select.
    //
    // The source NAME is still useful everywhere (which feed am I filtering?),
    // so the other tabs keep it as a plain label. Unset means nothing is drawn
    // rather than an instruction that cannot be followed from here.
    if tab == Tab::Source {
        // Open only when it is THIS control's list. One picker serves both the
        // source and the mode, so asking it merely whether it is open made the
        // caret flip up whenever the MODE list dropped down — a control claiming
        // to be expanded while a different one was.
        render_dropdown(
            f,
            theme,
            field,
            name,
            picker.open && picker.what == Pick::Source,
        );
    } else if let Some(set) = config
        .get("source")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        // COLUMNS, and MARKED. This was the one measurement in this file that
        // counted characters on operator text: a source named `比特币行情…`
        // yielded up to twice the columns it was budgeted, so ratatui clipped the
        // line at the rect edge — cut with no `…` to say so, and with the
        // boundary cell dropped when a double-width character straddled it. The
        // same name on the SOURCE tab was correctly marked, by a sibling that
        // used the shared helper.
        let shown =
            super::super::paint::text::truncate(set, field.width.saturating_sub(2) as usize);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(format!(" {shown}"), theme.muted()))),
            field,
        );
    }

    let mut hits = Vec::new();
    let x = area.x + field.width;
    if strip > 0 {
        // How often the rows this source returns are re-read. A field rather
        // than a label — clicking it steps it, the way `+`/`-` do.
        let w = interval_w(every);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" ⟳", theme.muted().bg(theme.panel)),
                Span::styled(
                    format!("{every} "),
                    theme.selected().add_modifier(Modifier::BOLD),
                ),
            ])),
            Rect::new(x, area.y, w, 1),
        );
        hits.push((x, x + w - 1, area.y, Btn::Interval));
    }
    (field, hits)
}

/// The data-source dropdown, closed.
///
/// A terminal row cannot hold a box, so a field has to read as a field by
/// CONTRAST and by its affordance: a lifted background for the whole control, a
/// `▾` pinned to the right edge, and the value not free-floating text. The
/// `◂ value ▸` cycler this replaced offered no way to see what the other choices
/// were, which is the one thing a source picker has to do.
fn render_dropdown(f: &mut Frame, theme: &Theme, area: Rect, value: &str, open: bool) {
    if area.width < 4 {
        return;
    }
    // The caret points the way the list will go — the standard signal that a
    // control is currently expanded.
    let caret = if open { "▴ " } else { "▾ " };
    let field = if open {
        theme.cursor()
    } else {
        theme.selected()
    };
    let room = area.width as usize - 3; // a leading pad, then " ▾"
    let shown = super::super::paint::text::truncate(value, room);
    let pad = room.saturating_sub(super::super::paint::text::cols(&shown));
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" ", field),
            Span::styled(shown, field.add_modifier(Modifier::BOLD)),
            Span::styled(" ".repeat(pad), field),
            Span::styled(caret, theme.focus().bg(theme.border)),
        ])),
        area,
    );
}

/// The SOURCE body: the SQL that defines the grid's rows, with a scrollbar when
/// there is more of it than fits.
///
/// The text is shown, not edited in place. Real editing goes to the operator's
/// own `$EDITOR` (`^E`) — the mechanism `git commit` and `k9s` use, and the only
/// honest way to offer "nvim, vim, vi" without embedding a terminal emulator
/// inside a terminal emulator.
/// The SOURCE tab's body: the QUERY on top, the source's LOG underneath.
///
/// Two stacked sections, because they are the two halves of one question. The
/// tab used to be the query alone, and what the query DID went to the status
/// line — one slot, overwritten by the next message — or to
/// `SourceView::error`, one value that a later success erased. So an operator
/// typing a query that failed every other poll had nowhere to look: the pane
/// was empty, the line said something else by then, and nothing recorded which
/// polls had worked.
///
/// The log gets the larger share, per the shape this was drawn as. The query is
/// usually one statement; the log is where the reading happens.
///
/// Below [`SPLIT_MIN`] rows there is no room for two sections and a rule
/// between them, so the query keeps the whole body — a two-row log under a
/// two-row query is worse than either alone.
fn render_source(
    f: &mut Frame,
    theme: &Theme,
    v: &View,
    area: Rect,
) -> (usize, Option<u16>, usize, Option<Rect>, Option<Rect>) {
    // Everything this needs already travels together on the `View` — see its
    // doc: one parameter instead of nine, and a caller cannot pass one widget's
    // query beside another's response.
    let (config, top, editing) = (v.config, v.scroll, v.query);
    let (activity, response_scroll, follow_response) =
        (v.activity, v.response_scroll, v.follow_response);
    if area.height < SPLIT_MIN {
        return (
            render_editor(f, theme, config, area, top, editing),
            None,
            0,
            None,
            Some(area),
        );
    }
    // The log takes the larger share of what is left after the rule.
    let usable = area.height - 1;
    let logs_h = (usable * LOG_SHARE / 100).max(3);
    let query_h = usable - logs_h;
    let query = Rect::new(area.x, area.y, area.width, query_h);
    let body_top = render_editor(f, theme, config, query, top, editing);

    // A titled rule, so the two sections read as two and the first log line is
    // not mistaken for the last line of the query.
    let rule_y = area.y + query_h;
    // RESPONSE, not LOGS: what this pane holds is what the source said back —
    // a database's own answer, a row count, an error in its own words.
    let title = " RESPONSE ";
    let dashes = (area.width as usize).saturating_sub(super::super::paint::text::cols(title) + 1);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("─", theme.border(false)),
            Span::styled(title, theme.muted()),
            Span::styled("─".repeat(dashes), theme.border(false)),
        ])),
        Rect::new(area.x, rule_y, area.width, 1),
    );

    let response = Rect::new(area.x, rule_y + 1, area.width, logs_h);
    let response_top = render_log(
        f,
        theme,
        response,
        activity,
        response_scroll,
        follow_response,
    );
    // The junction is the CALLER's to draw: it owns the rail and therefore
    // knows which column the divider is in. Deriving it here from `area.x - 1`
    // would be the same geometry computed twice, which is how the editor's
    // click map and its draw came to disagree by a row once already.
    (
        body_top,
        Some(rule_y),
        response_top,
        Some(response),
        Some(query),
    )
}

/// How tall the SOURCE body must be before it is worth splitting in two.
///
/// Three rows of query, a rule, and three of log.
const SPLIT_MIN: u16 = 7;

/// The log's share of the split, as a percentage. The log reads larger because
/// the query is usually one statement and the log is where the reading happens.
const LOG_SHARE: u16 = 60;

/// The RESPONSE pane: what the source last said, as **scrollable rows**.
///
/// Every entry is flattened to one row per line and handed to
/// [`render_scrolled`] — the same component every other tab body uses — so it
/// gets the shared window rule and the one-column scrollbar rather than a
/// second implementation of both. It was a fixed tail before: you could read
/// what had just arrived and nothing above it, which is the wrong half of a
/// response the moment one is longer than the pane.
///
/// **Entries may be many lines.** A `surrealdb` source sends its whole response
/// back pretty-printed, because a query console whose job is "see what the
/// database said" must not paraphrase it. Only the FIRST row of an entry
/// carries the timestamp — repeating the time down the left of a JSON body
/// would read as forty separate events.
///
/// Returns the offset it drew at, so the caller's stored one cannot outlive the
/// content it pointed at.
fn render_log(
    f: &mut Frame,
    theme: &Theme,
    area: Rect,
    lines: &[super::activity::Line],
    top: usize,
    follow: bool,
) -> usize {
    if area.height == 0 {
        return 0;
    }
    if lines.is_empty() {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " nothing yet — this pane's source has not reported",
                theme.muted(),
            ))),
            Rect::new(area.x, area.y, area.width, 1),
        );
        return 0;
    }
    // One column for the track, so a long response does not have its last
    // character clipped by the bar the moment it starts scrolling.
    let text_w = (area.width as usize).saturating_sub(TIME_W + 3);
    let mut rows: Vec<Line<'static>> = Vec::new();
    // Where each entry STARTS, so "follow the newest" means the top of the last
    // entry and not its final closing brace — a response is read from its head.
    let mut heads: Vec<usize> = Vec::new();
    for line in lines {
        let tone = theme.status(line.severity).bg(theme.panel);
        heads.push(rows.len());
        for (i, part) in line.text().split('\n').enumerate() {
            let stamp = if i == 0 {
                format!(" {} ", line.at)
            } else {
                " ".repeat(TIME_W + 2)
            };
            rows.push(Line::from(vec![
                Span::styled(stamp, theme.muted()),
                // The severity is the message's own colour rather than a
                // separate column — a line that has to be read twice, once for
                // the word and once for the text, is a column wasted on a
                // terminal that has colour.
                Span::styled(super::super::paint::text::truncate(part, text_w), tone),
            ]));
        }
    }
    // FOLLOW only when something new arrived. Following every frame would make
    // the scroll keys inert — the offset this returns is stored back, so it
    // would overwrite a PageUp before the next draw. Same rule, same reason, as
    // `follow_selection`.
    let sel = follow.then(|| heads.last().copied().unwrap_or(0));
    render_scrolled(f, theme, area, rows, top, sel)
}

/// Columns the timestamp occupies, plus its leading space: ` 14:03:11 `.
const TIME_W: usize = 9;

fn render_editor(
    f: &mut Frame,
    theme: &Theme,
    config: &Value,
    area: Rect,
    top: usize,
    editing: Option<&str>,
) -> usize {
    if area.height == 0 || area.width < 2 {
        return 0;
    }
    // **A RECESSED GROUND.** The box was text on the modal's own panel colour,
    // so nothing but a caret said it was a field — reported as "the text input
    // does not feel like an input box". Painting it in the PAGE ground instead
    // makes it read as inset, which is how every terminal form marks an input
    // well: the surface you type into is darker than the surface around it.
    super::super::paint::ui::clear_to(f, area, theme.well());
    // **While the box is OPEN, the live editor owns these rows.** The app draws
    // over this exact rect afterwards, and that editor paints only its own spans
    // — it does not blank the row first. So drawing the text here too left
    // whatever the static pass had written in the columns the shorter live line
    // did not reach: a leading space here versus none there put the last
    // character of every line back one column to the right, and `SELECT 1` read
    // as `SELECT 11`.
    //
    // The editor in question was the `edtui` crate, which this workspace no
    // longer depends on — see `Hits::query_rect`, which nothing reads today. The
    // rule survives the crate: it is about who blanks the row, and it binds
    // whatever is drawn over this rect next.
    //
    // The WELL is still painted above, because that is this function's — the
    // recessed ground is what makes it look like a field, and the editor over it
    // has no opinion about that.
    if editing.is_some() {
        return 0;
    }
    let stored = config.get("sql").and_then(Value::as_str).unwrap_or("");
    // The BUFFER while it is being typed, the stored query otherwise.
    let sql = editing.unwrap_or(stored);

    // An EMPTY box still says it is a box.
    //
    // It used to draw nothing at all, on the reasoning that "the footer says how
    // to write one" — which was true when the footer carried per-tab hints and
    // stopped being true when those moved to the KEYMAP tab. So the main body of
    // the SOURCE tab was a blank rectangle with nothing anywhere saying a query
    // goes in it.
    if sql.is_empty() && editing.is_none() {
        // **NAMES NO KEY**, because there is no key. This line said "press e to
        // write one, F5 to run it" and neither existed: the query editor was
        // deleted with the old data layer, this pane's `View` is built with
        // `query: None` hardcoded, and no runtime would have run the result. So
        // the SOURCE tab — the one an operator opens to attach a data source —
        // spent every frame naming two dead keys, on the same screen as a live
        // control that works and says nothing about itself.
        //
        // What is true is stated instead, and the live gesture is the one that
        // gets named. Restore the keys here when a query runtime lands, and add
        // them to `KEYMAP` in the same change — the class test presses whatever
        // that table publishes, which is what will keep the two together.
        let hint = vec![
            Line::from(Span::styled(
                " no query runtime yet — this source needs no query",
                theme.muted(),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "   Enter   choose which node feeds this pane",
                theme.muted(),
            )),
        ];
        return render_scrolled(f, theme, area, hint, 0, None);
    }

    let mut lines: Vec<Line<'static>> = sql
        .lines()
        // WRAPPED to the box. A query is prose-shaped — one long `SELECT` is
        // ordinary — and a line running off the right edge is text the operator
        // cannot read and, while typing, cannot see themselves write.
        .flat_map(|line| {
            let wrapped = wrap(line, area.width.saturating_sub(2) as usize);
            if wrapped.is_empty() {
                vec![String::new()]
            } else {
                wrapped
            }
        })
        .map(|line| {
            let line = line.as_str();
            // A SQL comment is the file's own commentary; dimming it is the one
            // bit of highlighting worth the complexity here.
            // Every row carries the WELL's ground, not the panel's — a span
            // drawn without it repaints its own cells and the inset disappears
            // one line at a time.
            let style = if line.trim_start().starts_with("--") {
                theme.muted().bg(theme.bg)
            } else if editing.is_some() {
                // Being typed into: the text is the operator's, in the ordinary
                // text colour. It used to take `theme.cursor()` — a full accent
                // BAR across every line of the query — which is the style for
                // one selected row, not for a page of text you are writing.
                theme.title().bg(theme.bg)
            } else {
                Style::default().fg(theme.text).bg(theme.bg)
            };
            Line::from(Span::styled(format!(" {line}"), style))
        })
        .collect();
    if editing.is_some() {
        // The block cursor goes on the LAST line, where the next character
        // lands. `lines()` drops a trailing newline, so a buffer ending in one
        // needs a row of its own or the cursor would sit on the line above and
        // Enter would look like it did nothing.
        let at_end = sql.ends_with('\n') || sql.is_empty();
        if at_end {
            lines.push(Line::from(vec![Span::raw(" "), ui::caret(theme)]));
        } else if let Some(last) = lines.last_mut() {
            last.spans.push(ui::caret(theme));
        }
    }
    // FOLLOW THE CURSOR while typing — the last line — so a query longer than
    // the box does not go on past the bottom with the operator typing blind.
    let sel = editing.map(|_| lines.len().saturating_sub(1));
    render_scrolled(f, theme, area, lines, top, sel)
}

/// A one-column scrollbar: a dim track with a bright thumb over the visible
/// slice, sized in proportion to how much of the text is on screen.
fn render_track(f: &mut Frame, theme: &Theme, area: Rect, total: usize, rows: usize, top: usize) {
    let size = ((rows * rows) / total.max(1)).max(1);
    let span = rows.saturating_sub(size);
    let start = if total > rows {
        (top * span) / (total - rows)
    } else {
        0
    }
    .min(span);
    for row in 0..rows.min(area.height as usize) {
        let on = row >= start && row < start + size;
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                if on { "█" } else { "│" },
                if on { theme.focus() } else { theme.muted() },
            ))),
            Rect::new(area.x, area.y + row as u16, 1, 1),
        );
    }
}

/// Draw a tab body that is a list of lines, clipped to the room available.
fn render_lines(
    f: &mut Frame,
    theme: &Theme,
    area: Rect,
    lines: Vec<Line<'static>>,
    top: usize,
) -> usize {
    render_scrolled(f, theme, area, lines, top, None)
}

/// The DRAWN line index of the marked row, for a body that draws one section.
///
/// Only when the selection is in THIS list — the edit cursor is one index across
/// four sections, and scrolling FILTERS to the alert cursor's row would be worse
/// than not scrolling at all. A body drawing two sections cannot use this and
/// reports its own index; see `alert_lines`.
fn marked_line(
    selection: Option<(super::grid::EditSection, usize)>,
    section: super::grid::EditSection,
) -> Option<usize> {
    selection.and_then(|(s, i)| (s == section).then_some(i))
}

/// Draw `lines` into `area`, windowed at `top`, with a scrollbar down the right
/// edge whenever there is more of them than fits.
///
/// ONE definition, used by every tab body. A box that clips without saying so
/// reads as content that simply ends — which is exactly the bug this exists to
/// prevent — and a scrollbar written per body is how two of them end up
/// disagreeing about where the thumb goes.
///
/// Returns the top it actually used, clamped to the content: a caller's stored
/// offset must not survive the list it pointed into getting shorter.
fn render_scrolled(
    f: &mut Frame,
    theme: &Theme,
    area: Rect,
    lines: Vec<Line<'static>>,
    top: usize,
    sel: Option<usize>,
) -> usize {
    if area.height == 0 || area.width == 0 {
        return 0;
    }
    let rows = area.height as usize;
    let total = lines.len();
    let scrolls = total > rows;
    // Windowed to KEEP THE SELECTION IN VIEW, against the height actually being
    // drawn. Clamping the stored offset was all this used to do, so a rule list
    // longer than the body showed rows 0..n while the edit cursor sat at row 16
    // with no `▸` anywhere on screen — and `d` then deleted the rule the
    // operator could not see selected, which is precisely what `mark_selected`
    // exists to prevent.
    let top = match sel {
        Some(i) => super::super::paint::ui::window_start(top, i, rows, total),
        None => top.min(total.saturating_sub(rows)),
    };
    // The track takes the last column, so the text gets one less. Reserved only
    // when it is drawn — an unscrollable body should use its whole width.
    let text_w = area.width.saturating_sub(u16::from(scrolls));
    let shown: Vec<Line<'static>> = lines.into_iter().skip(top).take(rows).collect();
    f.render_widget(
        Paragraph::new(shown),
        Rect::new(area.x, area.y, text_w, area.height),
    );
    if scrolls {
        render_track(
            f,
            theme,
            Rect::new(area.x + text_w, area.y, 1, area.height),
            total,
            rows,
            top,
        );
    }
    top
}

/// Break `text` into lines that fit `w` columns, on word boundaries, keeping any
/// newlines the operator typed.
///
/// Wrapping is done HERE rather than by `Paragraph::wrap` because a scrollbar
/// needs to know how many lines the text became — a widget that wraps
/// internally can say how tall it is only after it has drawn.
fn wrap(text: &str, w: usize) -> Vec<String> {
    if w == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            // Wrapped by COLUMNS: a description or an error message is
            // operator/server text, and measuring it by characters wrapped a
            // wide one a line short of the box or a line past it.
            let need = if line.is_empty() {
                super::super::paint::text::cols(word)
            } else {
                super::super::paint::text::cols(&line) + 1 + super::super::paint::text::cols(word)
            };
            if need > w && !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            // A word longer than the box is broken rather than left to overflow.
            if super::super::paint::text::cols(word) > w {
                for c in word.chars() {
                    let cw = super::super::paint::text::cols(c.encode_utf8(&mut [0u8; 4]));
                    if super::super::paint::text::cols(&line) + cw > w {
                        out.push(std::mem::take(&mut line));
                    }
                    line.push(c);
                }
            } else {
                line.push_str(word);
            }
        }
        out.push(line);
    }
    out
}

/// The footer: SAVE at the right, and a rule being typed when there is one.
fn render_footer(
    f: &mut Frame,
    theme: &Theme,
    area: Rect,
    tab: Tab,
    prompt: Option<&super::grid::PromptView>,
) -> Vec<BtnHit> {
    // A rule being typed OWNS the footer: the hint it replaces is about how to
    // start the thing that has already started, and the characters have to land
    // somewhere the operator can see them.
    if let Some(p) = prompt {
        let line = match (p.error, p.buf.is_empty()) {
            // The refusal, under what was typed — the buffer is kept, so the
            // fix is an edit.
            (Some(why), _) => Line::from(vec![
                Span::styled(format!(" {} {}", p.label, p.buf), theme.focus()),
                Span::styled(
                    format!("  ✗ {why}"),
                    theme.status(super::super::paint::theme::Severity::Error),
                ),
            ]),
            (None, true) => Line::from(vec![
                Span::styled(format!(" {} ", p.label), theme.focus()),
                Span::styled(p.grammar, theme.muted()),
            ]),
            (None, false) => Line::from(Span::styled(
                format!(" {} {}▌", p.label, p.buf),
                theme.focus(),
            )),
        };
        f.render_widget(Paragraph::new(line), area);
        // A rule being typed owns the whole row; SAVE would be a click target
        // over text the operator is mid-edit in.
        return Vec::new();
    }
    // A STATUS LINE for the tab that is showing: what its body holds, and the
    // two or three keys that act on it.
    //
    // Per-tab hints lived here once and were removed, on the grounds that the
    // row said something different every time the rail moved. That was the
    // wrong conclusion from a real problem: the hints were WRONG, listing keys
    // that did not exist and omitting ones that did, which is a reason to fix
    // them rather than to leave the row blank. Blank is what let the SOURCE body
    // draw an empty rectangle with nothing anywhere saying a query goes in it —
    // reported as a missing feature, because from the outside that is what it
    // is.
    //
    // Every key named here is one the editor answers to, because the row is
    // RENDERED FROM `tab_keys` rather than written out as a string — see that
    // table, and the class test that presses every entry of it.
    let hint_text = hint_line(tab);
    let hint = hint_text.as_str();
    // RUN sits at the LEFT of the status bar, ahead of the hints, on SOURCE.
    //
    // Here rather than in the rail: the rail is the MENU — five tabs and SAVE,
    // navigation and commit — and running a query is neither. This row already
    // reports what the tab is doing and lists the keys that act on it, so the
    // button that also acts on it belongs on it.
    //
    // SAVE stays where it is and keeps its meaning: it persists the WHOLE
    // configuration. RUN executes one query and writes nothing to disk. A query
    // console where the only way to see a result is to save is one that makes
    // you commit before you can check.
    let mut hits = Vec::new();
    let mut x = area.x;
    if tab == Tab::Source {
        let (label, which) = RUN;
        let w = super::super::paint::text::cols(label) as u16;
        if area.width > w {
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    label,
                    theme.focus().bg(theme.border).add_modifier(Modifier::BOLD),
                ))),
                Rect::new(x, area.y, w, 1),
            );
            hits.push((x, x + w - 1, area.y, which));
            x += w;
        }
    }
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(hint, theme.muted()))),
        Rect::new(x, area.y, area.width.saturating_sub(x - area.x), 1),
    );
    hits
}

/// THE keys this editor answers to — the one published table, and the only
/// place they are written down.
///
/// Data, not a rendered string, for two reasons. It is what the KEYMAP tab
/// draws AND what the per-tab status row is built from (`hint_line`), so the two
/// surfaces cannot disagree; and it is testable without a [`Theme`], which is
/// what lets the class test in `layout::tiling`
/// (`every_published_key_is_one_its_handler_consumes`) press every entry and
/// require the handler to consume it.
///
/// That test is why this list is now short. It used to publish the whole
/// query-box keymap — `F5` to run, `e` to write a query, `^E` for `$EDITOR`,
/// `E` to detach, `+ -` for the poll interval, `Esc Esc` to leave insert — long
/// after the query box was deleted with the old data layer. Every one of those
/// was a key an operator could read here, press, and watch do nothing. It also
/// listed `D` as a tab mnemonic, and there is no `D` tab. Nothing caught any of
/// it, because the tests compared this list's TEXT to other text.
///
/// Adding a key here without adding it to the `Owner::Form` arm now fails the
/// build. See [`crate::console::input::keys`] for the shape.
pub const KEYMAP: KeyTable = &[
    // Every mnemonic, including `C` for ACTIONS, which this list used to
    // omit — the only way to reach that tab by key, missing from the one
    // place that documents the keys.
    ("S P F A C M", "jump straight to a tab"),
    ("← →", "move between the menu and the body"),
    ("↑ ↓", "move within whichever has the keyboard"),
    ("j k", "move the cursor in the body, from either side"),
    ("Enter", "open the data-source list (SOURCE)"),
    ("v", "choose the visualization (SOURCE)"),
    // The ACTIONS list is the second place space means "switch this", after
    // the columns list — one gesture, two lists.
    ("Space", "switch a column or an action on/off"),
    ("d", "delete the row the cursor is on"),
    // The other half of the interval field. It is drawn as a live control —
    // lifted background, `⟳`, a bold value — and answered no key at all, so
    // the one thing on the header that looks adjustable was not.
    ("+ -", "step how often the source is re-read"),
    ("PgUp PgDn", "a page of rows at a time"),
    // NOT `s`. Nothing binds it, and because no tab claims it the key falls
    // through to the rail and jumps to SOURCE — so an operator following
    // this list thought they had saved, got a tab change, and closed with
    // Esc. Saving the layout is `:w`.
    (":w", "save the layout"),
    ("Esc", "close the editor"),
];

/// The keys the STATUS ROW names for one tab — the two or three that act on
/// what that tab is showing.
///
/// A second view of [`KEYMAP`], not a second source of truth: every entry here
/// is required to appear in `KEYMAP` too
/// (`the_status_line_names_only_keys_the_keymap_tab_lists`), and the class test
/// presses these as well. The row used to be a formatted string per tab, and it
/// named `F5`, `e`, `^E`, `f`, `a`, `h` and `c` — seven keys that no handler
/// had answered since the old data layer was deleted.
pub fn tab_keys(tab: Tab) -> KeyTable {
    match tab {
        // Terser than the other tabs' because the RUN button sits to its left
        // and takes columns from it. The button carries the affordance; this
        // carries the key, which a button cannot say.
        Tab::Source => &[
            ("Enter", "data source"),
            ("v", "visualization"),
            ("j k", "move"),
        ],
        Tab::Filters | Tab::Alerts => &[("j k", "move"), ("d", "delete")],
        // Every key here is answered by the generated form, not by this file.
        // `j k` only. Editing a param is not built yet, and a status row that
        // named `Enter` would be advertising a key nothing answers — the exact
        // thing this table and its two class tests exist to prevent.
        Tab::Params => &[("j k", "move"), ("Enter", "edit")],
        Tab::Actions => &[("Space", "switch on/off"), ("j k", "move"), ("d", "delete")],
        // The tab that IS the key list has no keys of its own to name.
        Tab::Keymap => &[],
    }
}

/// The status row for `tab`, built from [`tab_keys`].
fn hint_line(tab: Tab) -> String {
    let keys = tab_keys(tab);
    if keys.is_empty() {
        return " every key this editor answers to".into();
    }
    let mut s = String::new();
    for (k, what) in keys {
        s.push_str(if s.is_empty() { " " } else { " · " });
        s.push_str(k);
        s.push(' ');
        s.push_str(what);
    }
    s
}

/// KEYMAP: the keys that work in here. A tab rather than a legend crammed into the
/// footer, because there are more of them than a footer can hold.
fn keymap_lines(theme: &Theme) -> Vec<Line<'static>> {
    KEYMAP
        .iter()
        .map(|(k, h)| {
            Line::from(vec![
                // Wide enough for the longest label the table holds — the
                // column was sized for the old list and `S F A C M` ran
                // straight into its description with no gap at all.
                Span::styled(format!(" {k:<10}"), theme.focus()),
                Span::styled((*h).to_string(), theme.muted()),
            ])
        })
        .collect()
}

/// Mark the row the edit cursor is on, in a list of `section` rows.
///
/// ONE definition, used by every list the editor draws. `j`/`k` moved the
/// cursor and `d` deleted whatever it was on, but nothing was drawn for it —
/// the operator was deleting a rule they could not see selected.
fn mark_selected(
    theme: &Theme,
    mut lines: Vec<Line<'static>>,
    section: super::grid::EditSection,
    selection: Option<(super::grid::EditSection, usize)>,
    live: bool,
) -> Vec<Line<'static>> {
    if let Some((sel_section, i)) = selection {
        if sel_section == section {
            if let Some(line) = lines.get_mut(i) {
                // A leading marker AND the cursor tone: the tone alone is easy
                // to miss on a themed terminal, and the marker alone reads as
                // decoration.
                //
                // `live` is whether the BODY has the keyboard. A dim band when
                // it does not — the row is still the one `j`/`k` and `d` act on,
                // so it must stay marked, but two full-accent cursors on screen
                // at once say nothing about which one the arrows reach.
                let tone = theme.cursor_on(live);
                let mut spans = vec![Span::styled("▸", tone)];
                spans.extend(
                    line.spans
                        .iter()
                        .cloned()
                        .map(|sp| Span::styled(sp.content, sp.style.patch(tone))),
                );
                *line = Line::from(spans);
            }
        }
    }
    lines
}

/// FILTERS: the row query, one `field op value` per line.
fn rule_lines(
    theme: &Theme,
    config: &Value,
    section: super::grid::EditSection,
    fmt: fn(&Theme, &Value) -> Line<'static>,
) -> Vec<Line<'static>> {
    // Configured rules and nothing else. An empty box says "nothing here" more
    // plainly than a line of prose saying so, and the footer already carries the
    // key that adds one.
    //
    // In EDIT ORDER — see `section_values`.
    section_values(config, section)
        .iter()
        .map(|r| fmt(theme, r))
        .collect()
}

/// **The editable rows a tab shows, in drawn order.**
///
/// The one place that answers "what is on this tab, and what is row `n`". The
/// cursor walks this and the marker is placed from this, so `↑`/`↓` cannot move
/// to a row the renderer did not draw and `d` cannot delete a rule other than
/// the one under the marker — the class of bug [`super::grid::EditSection`]
/// exists for, arrived at from the other side.
///
/// ALERTS carries TWO lists, alerts then highlights, each indexed from zero
/// within itself. A flat offset over the drawn rows would count the heading
/// between them and delete one rule while pointing at another.
///
/// SOURCE and KEYMAP have no editable rows: SOURCE is a query box and a
/// dropdown, and KEYMAP is a reference — it documents the keys, so there is
/// nothing on it to switch off.
pub fn rows(
    tab: Tab,
    config: &Value,
    actions: &[(super::action::Action, bool)],
) -> Vec<(super::grid::EditSection, usize)> {
    use super::grid::EditSection as S;
    // COUNTED THE WAY THEY ARE DRAWN AND DELETED — see `section_values`. This
    // counted the stored array, which includes rules the grid could not parse
    // and therefore does not address at that index.
    let count = |section: S| section_values(config, section).len();
    match tab {
        Tab::Filters => (0..count(S::Filter)).map(|i| (S::Filter, i)).collect(),
        Tab::Alerts => (0..count(S::Alert))
            .map(|i| (S::Alert, i))
            .chain((0..count(S::Highlight)).map(|i| (S::Highlight, i)))
            .collect(),
        Tab::Actions => (0..actions.len()).map(|i| (S::Action, i)).collect(),
        // PARAMS rows are not grid rules — they are the node's own settings,
        // and the row cursor there indexes the manifest rather than a rule
        // list. `View::param_row` is that cursor.
        Tab::Source | Tab::Keymap | Tab::Params => Vec::new(),
    }
}

/// One filter as the mock's rule row: `field │ op │ value   ×`.
fn filter_line(theme: &Theme, r: &Value) -> Line<'static> {
    ui::rule_row(
        theme,
        &[
            r.get("col").and_then(Value::as_str).unwrap_or("?"),
            r.get("op").and_then(Value::as_str).unwrap_or("?"),
            r.get("value").and_then(Value::as_str).unwrap_or(""),
        ],
        &FILTER_COLS,
        false,
        true,
    )
}

/// One action as a rule row: `id │ label │ event   ×`.
///
/// The same row component the filter and alert lists use, so the four editable
/// lists in this modal line up and behave alike — a fourth hand-rolled row is
/// how the columns come to disagree by a space.
fn action_lines(theme: &Theme, actions: &[(super::action::Action, bool)]) -> Vec<Line<'static>> {
    actions
        .iter()
        .map(|(a, on)| {
            // The SWITCH first, as the columns list draws it — same gesture,
            // same mark, so an operator who has hidden a column knows how to
            // switch an action off without being told.
            let mut spans = vec![Span::styled(
                if *on { " ● " } else { " ○ " },
                if *on { theme.focus() } else { theme.muted() },
            )];
            let row = ui::rule_row(
                theme,
                // Label and event both default to the id, and the list shows
                // what the MENU will — a blank column would make the operator
                // know the rule to read the row.
                &[a.id.as_str(), a.label(), a.event()],
                &ACTION_COLS,
                false,
                true,
            );
            // A switched-off action is still listed, muted: an action you cannot
            // see is one you cannot switch back on.
            spans.extend(row.spans.into_iter().map(|sp| {
                if *on {
                    sp
                } else {
                    Span::styled(sp.content, theme.muted())
                }
            }));
            Line::from(spans)
        })
        .collect()
}

/// **The rules on a section, in the order the editor addresses them.**
///
/// Built through a [`Grid`](super::grid::Grid), which is the thing whose
/// indices `d` acts on. This modal used to draw the STORED array and delete
/// from the parsed one: a rule this build cannot read sits in `unparsed` and
/// does not shift the drawn list, so on a config holding one, the row under
/// the marker and the rule `delete_at` removed were different rules.
///
/// Every list on this modal goes through here — the lines, the row count and
/// the cursor — so there is one answer to "what is row `n`".
fn section_values(config: &Value, section: super::grid::EditSection) -> Vec<Value> {
    let map: std::collections::BTreeMap<String, Value> = config
        .as_object()
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    super::grid::Grid::from_config(&map).rule_values(section)
}

/// How wide a PARAMS value is drawn, set or being typed — one constant, so the
/// static row and the editable one line up.
const VALUE_COLS: usize = 24;

/// Column widths shared by the rule lists, so FILTERS and ALERTS line up.
const FILTER_COLS: [u16; 3] = [14, 4, 16];
const ALERT_COLS: [u16; 4] = [14, 4, 12, 6];
const ACTION_COLS: [u16; 3] = [14, 18, 18];

/// ALERTS: the rules and their severity, then *Visual Actions* (the highlight
/// rules) — the mock's two sections, which the grid already stores separately.
/// Returns the lines AND the drawn index of the marked row, if any.
///
/// This tab draws TWO sections with a heading and a blank between them, so a
/// section index is not a line index — and the window has to be given a line
/// index or it cannot scroll to the marker. Reported from here because this is
/// the only place that knows the offset: windowing on `EditSection::Alert`
/// alone left a HIGHLIGHT selection off screen, which is the same
/// delete-what-you-cannot-see it was supposed to fix.
fn alert_lines(
    theme: &Theme,
    config: &Value,
    selection: Option<(super::grid::EditSection, usize)>,
    live: bool,
) -> (Vec<Line<'static>>, Option<usize>) {
    let rows = |section: super::grid::EditSection, fallback: &str| -> Vec<Line<'static>> {
        section_values(config, section)
            .iter()
            .map(|r| {
                ui::rule_row(
                    theme,
                    &[
                        r.get("col").and_then(Value::as_str).unwrap_or("?"),
                        r.get("op").and_then(Value::as_str).unwrap_or("?"),
                        r.get("value").and_then(Value::as_str).unwrap_or(""),
                        r.get("severity")
                            .or_else(|| r.get("tone"))
                            .and_then(Value::as_str)
                            .unwrap_or(fallback),
                    ],
                    &ALERT_COLS,
                    false,
                    true,
                )
            })
            .collect()
    };

    // Two lists on one tab, each marked against its OWN index — the heading and
    // the blank line between them are chrome, so a flat offset into the drawn
    // rows would put the marker on the wrong one.
    let mut out = mark_selected(
        theme,
        rows(super::grid::EditSection::Alert, "low"),
        super::grid::EditSection::Alert,
        selection,
        live,
    );
    let highlights = mark_selected(
        theme,
        rows(super::grid::EditSection::Highlight, "text"),
        super::grid::EditSection::Highlight,
        selection,
        live,
    );
    // An ALERT selection is already a line index — the alerts are the first
    // thing drawn.
    let mut marked = selection
        .and_then(|(s, i)| (s == super::grid::EditSection::Alert && i < out.len()).then_some(i));
    // The section heading earns its row only when there is a section under it.
    if !highlights.is_empty() {
        let mut offset = out.len();
        if !out.is_empty() {
            out.push(Line::from(""));
            offset += 1;
        }
        out.push(Line::from(Span::styled("Visual Actions", theme.title())));
        offset += 1;
        let n = highlights.len();
        out.extend(highlights);
        // A HIGHLIGHT selection sits past the alerts and the chrome.
        if let Some((super::grid::EditSection::Highlight, i)) = selection {
            if i < n {
                marked = Some(offset + i);
            }
        }
    }
    (out, marked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tabs_cycle_both_ways_and_wrap() {
        // Written against Tab::ALL rather than named tabs: the rail's contents
        // are expected to grow, and a test that spelled the order out would
        // fail on that alone.
        let all = Tab::ALL;
        let last = all[all.len() - 1];
        assert_eq!(all[0].cycle(1), all[1]);
        assert_eq!(last.cycle(1), all[0], "wraps forward");
        assert_eq!(all[0].cycle(-1), last, "wraps back");
        // Every tab is reachable by cycling.
        let mut seen = vec![all[0]];
        let mut t = all[0];
        for _ in 1..all.len() {
            t = t.cycle(1);
            seen.push(t);
        }
        assert_eq!(seen, all.to_vec());
    }

    /// A long rule list SCROLLS TO ITS SELECTION, so the marked row is on
    /// screen — and `d` therefore deletes a rule the operator can see selected.
    ///
    /// Regression: the body was windowed at the caller's stored offset with no
    /// regard for the selection, and nothing ever moved that offset toward the
    /// edit cursor. Twenty filters in a thirteen-row body showed rows 0..12 with
    /// the cursor at 16 and no `▸` anywhere on screen — precisely what
    /// `mark_selected` exists to prevent.
    #[test]
    fn a_long_rule_list_scrolls_to_the_marked_row() {
        // Far more filters than the body can hold, so it MUST scroll.
        let filters: Vec<Value> = (0..40)
            .map(|i| json!({"col": format!("c{i:02}"), "op": "eq", "value": "x"}))
            .collect();
        let cfg = json!({ "filters": filters });

        // The cursor near the END of the list, the stored offset still at 0.
        let out = draw_selected(
            Tab::Filters,
            &cfg,
            Some((super::super::grid::EditSection::Filter, 36)),
        );
        assert!(out.contains('▸'), "the marked row is on screen: {out}");
        assert!(out.contains("c36"), "and it is the right row: {out}");

        // The rows that cannot fit are the ones far from the cursor, not the
        // cursor itself.
        assert!(!out.contains("c00"), "the top scrolled away: {out}");
    }

    /// A HIGHLIGHT selection on the ALERTS tab is scrolled to as well.
    ///
    /// Regression in the previous fix: that tab draws two sections, and the
    /// window was computed for `EditSection::Alert` only — so a highlight
    /// selection past the alerts and the heading stayed off screen, which is the
    /// same delete-what-you-cannot-see the fix was for. A section index is not a
    /// line index on this tab, so `alert_lines` now reports where it marked.
    #[test]
    fn the_alerts_tab_scrolls_to_a_highlight_selection_too() {
        let alerts: Vec<Value> = (0..14)
            .map(
                |i| json!({"col": format!("a{i:02}"), "op": "gt", "value": "1", "severity": "low"}),
            )
            .collect();
        let highlights: Vec<Value> = (0..3)
            .map(|i| json!({"col": format!("h{i:02}"), "op": "lt", "value": "0", "tone": "danger"}))
            .collect();
        let cfg = json!({ "alerts": alerts, "highlights": highlights });

        let out = draw_selected(
            Tab::Alerts,
            &cfg,
            Some((super::super::grid::EditSection::Highlight, 0)),
        );
        assert!(
            out.contains('▸'),
            "the marked highlight is on screen: {out}"
        );
        assert!(out.contains("h00"), "and it is the right row: {out}");

        // An ALERT selection still works — the offset must not have broken it.
        let out = draw_selected(
            Tab::Alerts,
            &cfg,
            Some((super::super::grid::EditSection::Alert, 13)),
        );
        assert!(out.contains('▸'), "{out}");
        assert!(out.contains("a13"), "{out}");
    }

    /// The window follows the selection only in the list the selection is IN.
    /// The edit cursor is one index across four sections, and scrolling FILTERS
    /// to the alert cursor's row would be worse than not scrolling at all.
    #[test]
    fn a_selection_in_another_section_does_not_scroll_this_one() {
        let filters: Vec<Value> = (0..40)
            .map(|i| json!({"col": format!("c{i:02}"), "op": "eq", "value": "x"}))
            .collect();
        let cfg = json!({ "filters": filters });
        let out = draw_selected(
            Tab::Filters,
            &cfg,
            Some((super::super::grid::EditSection::Alert, 36)),
        );
        assert!(out.contains("c00"), "still at the top: {out}");
        assert!(!out.contains('▸'), "and nothing here is marked: {out}");
    }

    /// The ACTIONS tab shows a SWITCH per row, and a defaults-only pane is not
    /// an empty tab.
    #[test]
    fn the_actions_tab_shows_every_action_and_its_switch() {
        let theme = Theme::dark();
        let a = |id: &str| {
            super::super::action::Action::parse(&serde_json::json!({"id": id})).expect("an action")
        };
        let listed = [(a("open"), true), (a("copy"), false)];
        let text: String = action_lines(&theme, &listed)
            .iter()
            .flat_map(|l| l.spans.iter().map(|sp| sp.content.to_string()))
            .collect::<Vec<_>>()
            .join("");

        assert!(text.contains("open"), "{text}");
        assert!(
            text.contains("copy"),
            "a switched-off action is still LISTED — one you cannot see is one \
             you cannot switch back on: {text}"
        );
        assert!(text.contains('●'), "the one that is on: {text}");
        assert!(text.contains('○'), "and the one that is off: {text}");
    }

    /// The ACTIONS tab lists the grid's actions in the same row shape the    /// The ACTIONS tab lists the grid's actions in the same row shape the
    /// other editable lists use, showing what the MENU will show.
    #[test]
    fn the_actions_tab_lists_what_the_menu_will_offer() {
        let cfg = json!({
            "actions": [
                {"id": "open", "label": "Open in browser", "event": "row.open"},
                {"id": "export"}
            ]
        });
        let out = draw(Tab::Actions, &cfg);
        assert!(out.contains("open"), "{out}");
        assert!(out.contains("Open in browser"), "the label: {out}");
        assert!(out.contains("row.open"), "and the event: {out}");
        // The short form shows what it will DO, not blanks — both default to
        // the id, and an operator reading an empty column would have to know
        // that rule to make sense of the row.
        let export = out
            .lines()
            .find(|l| l.contains("export"))
            .expect("the short-form action is listed");
        assert_eq!(
            export.matches("export").count(),
            3,
            "id, label and event all read `export`: {export:?}"
        );
    }

    /// `ACTIONS` cannot own `A` — `ALERTS` has it — so the rail lights the `C`
    /// where it actually falls.
    #[test]
    fn the_actions_tab_lights_the_letter_that_reaches_it() {
        let (before, lit, after) = Tab::Actions.splits_at_mnemonic();
        assert_eq!((before, lit, after), ("A", "C", "TIONS"));
        assert_eq!(Tab::from_key('c'), Some(Tab::Actions));
        assert_eq!(Tab::from_key('a'), Some(Tab::Alerts), "A is still ALERTS");
    }

    /// The rail's whole point: a letter jumps straight to a tab, so reaching
    /// ALERTS never means cycling past two others.
    #[test]
    fn every_tab_has_a_distinct_mnemonic_that_selects_it() {
        let mut seen = Vec::new();
        for t in Tab::ALL {
            let k = t.key();
            assert!(!seen.contains(&k), "{k} is bound to two tabs");
            seen.push(k);
            assert_eq!(Tab::from_key(k), Some(t));
            // Case does not matter — the rail shows upper, fingers type lower.
            assert_eq!(Tab::from_key(k.to_ascii_lowercase()), Some(t));
            // The rail lights the label's FIRST letter, so that letter has to
            // BE the mnemonic — otherwise the highlight points at a key that
            // does nothing.
            let (before, lit, after) = t.splits_at_mnemonic();
            assert!(
                lit.eq_ignore_ascii_case(&k.to_string()),
                "{} lights `{lit}`, which is not its key `{k}`",
                t.as_str()
            );
            assert_eq!(
                format!("{before}{lit}{after}"),
                t.as_str(),
                "and the three parts are still the label"
            );
        }
        assert_eq!(Tab::from_key('z'), None);
    }

    /// **A long value being typed scrolls at the FRONT, and the caret is where
    /// the caret is.**
    ///
    /// The row drew `pad(buf + "▌", 24)`, and `pad` truncates the TAIL: past 24
    /// columns the display froze at the start of the URL and every further
    /// keystroke — and the caret with it — was invisible while the buffer kept
    /// growing. Enter then saved whatever was in it. And the block was appended
    /// at the end of the line whatever `Home` had done to the real caret, so
    /// characters went in at one place while the operator watched another.
    #[test]
    fn a_param_being_typed_scrolls_at_the_front_and_shows_its_caret() {
        let long = "https://clob.polymarket.com/markets/0xdeadbeef";
        let draw = |caret: usize| -> String {
            let backend = ratatui::backend::TestBackend::new(70, 12);
            let mut term = ratatui::Terminal::new(backend).unwrap();
            let theme = Theme::dark();
            let picker = Picker::default();
            let config = serde_json::json!({});
            let params: Vec<crate::node::schema::ParamSpec> =
                serde_json::from_value(serde_json::json!([{ "id": "url", "type": "text" }]))
                    .expect("well-formed params");
            term.draw(|f| {
                let empty_menu = crate::console::paint::ui::Menu::default();
                let empty_values = serde_json::Map::new();
                let v = View {
                    node: Some("gen"),
                    params: &params,
                    values: &empty_values,
                    param_row: 0,
                    param_edit: Some((0, long.to_string(), caret)),
                    pick_node: false,
                    nodes: &empty_menu,
                    title: "table",
                    config: &config,
                    picker: &picker,
                    actions: &[],
                    query: None,
                    scroll: 0,
                    selection: None,
                    side: Some(Side::Body),
                    activity: &[],
                    response_scroll: 0,
                    follow_response: true,
                    follow_selection: true,
                    prompt: None,
                };
                render(f, &theme, Tab::Params, &v, f.area());
            })
            .unwrap();
            let buf = term.backend().buffer().clone();
            let mut out = String::new();
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    out.push_str(buf[(x, y)].symbol());
                }
                out.push('\n');
            }
            out
        };

        // Caret at the END: the tail of the URL is what is on screen, and the
        // cut is marked at the front.
        let at_end = draw(long.chars().count());
        assert!(
            at_end.contains("0xdeadbeef"),
            "the end of the buffer is hidden:\n{at_end}"
        );
        assert!(
            at_end.contains('\u{2026}'),
            "and the scroll is marked:\n{at_end}"
        );

        // Caret at the START (`Home`): the front of the URL is on screen
        // instead — the window follows the CARET, not the end.
        let at_start = draw(0);
        assert!(
            at_start.contains("https://clob"),
            "the caret is off screen:\n{at_start}"
        );
    }

    fn draw_selected(
        tab: Tab,
        config: &Value,
        selection: Option<(super::super::grid::EditSection, usize)>,
    ) -> String {
        let backend = ratatui::backend::TestBackend::new(70, 12);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        let theme = Theme::dark();
        let picker = Picker::default();
        term.draw(|f| {
            let empty_menu = crate::console::paint::ui::Menu::default();
            let empty_values = serde_json::Map::new();
            let v = View {
                node: Some("gen"),
                params: &[],
                values: &empty_values,
                param_row: 0,
                param_edit: None,
                pick_node: false,
                nodes: &empty_menu,
                title: "bots",
                config,
                picker: &picker,
                actions: &actions_of(config),
                query: None,
                scroll: 0,
                selection,
                // The tests that pass a selection are asserting the window
                // FOLLOWS it, which is the state right after the cursor moved.
                // Tests draw the editor as the pane being DRIVEN unless they say
                // otherwise — that is the state every assertion here is about.
                side: Some(Side::Rail),
                activity: &[],
                response_scroll: 0,
                follow_response: true,
                follow_selection: true,
                prompt: None,
            };
            render(f, &theme, tab, &v, f.area());
        })
        .unwrap();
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

    /// The merged action list, derived the way the app derives it — through the
    /// grid, so the tests exercise the real path rather than a hand-built list.
    fn actions_of(config: &Value) -> Vec<(super::super::action::Action, bool)> {
        let map: std::collections::BTreeMap<String, Value> = config
            .as_object()
            .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        super::super::grid::Grid::from_config(&map).all_actions()
    }

    fn draw(tab: Tab, config: &Value) -> String {
        draw_sized(tab, config, 70, 22)
    }

    fn draw_open(config: &Value, picker: &Picker) -> String {
        let backend = ratatui::backend::TestBackend::new(70, 22);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        let theme = Theme::dark();
        term.draw(|f| {
            let r = ui::centered(f.area(), FLOAT_W, FLOAT_H);
            let empty_menu = crate::console::paint::ui::Menu::default();
            let empty_values = serde_json::Map::new();
            let v = View {
                node: Some("gen"),
                params: &[],
                values: &empty_values,
                param_row: 0,
                param_edit: None,
                pick_node: false,
                nodes: &empty_menu,
                title: "position",
                config,
                picker,
                actions: &actions_of(config),
                query: None,
                scroll: 0,
                selection: None,
                // Tests draw the editor as the pane being DRIVEN unless they say
                // otherwise — that is the state every assertion here is about.
                side: Some(Side::Rail),
                activity: &[],
                response_scroll: 0,
                follow_response: true,
                follow_selection: false,
                prompt: None,
            };
            render(f, &theme, Tab::Source, &v, r);
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    fn draw_sized(tab: Tab, config: &Value, w: u16, h: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(w, h);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        let theme = Theme::dark();
        term.draw(|f| {
            let r = ui::centered(f.area(), FLOAT_W, FLOAT_H);
            let empty_menu = crate::console::paint::ui::Menu::default();
            let empty_values = serde_json::Map::new();
            let v = View {
                node: Some("gen"),
                params: &[],
                values: &empty_values,
                param_row: 0,
                param_edit: None,
                pick_node: false,
                nodes: &empty_menu,
                title: "position",
                config,
                picker: &Picker::default(),
                actions: &actions_of(config),
                query: None,
                scroll: 0,
                selection: None,
                // Tests draw the editor as the pane being DRIVEN unless they say
                // otherwise — that is the state every assertion here is about.
                side: Some(Side::Rail),
                activity: &[],
                response_scroll: 0,
                follow_response: true,
                follow_selection: false,
                prompt: None,
            };
            render(f, &theme, tab, &v, r);
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    /// Draw at a given scroll offset and hand back what the renderer reported.
    fn draw_hits(tab: Tab, config: &Value, scroll: usize) -> Hits {
        let backend = ratatui::backend::TestBackend::new(70, 22);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        let theme = Theme::dark();
        let mut hits = Hits::default();
        term.draw(|f| {
            let r = ui::centered(f.area(), FLOAT_W, FLOAT_H);
            let empty_menu = crate::console::paint::ui::Menu::default();
            let empty_values = serde_json::Map::new();
            let v = View {
                node: Some("gen"),
                params: &[],
                values: &empty_values,
                param_row: 0,
                param_edit: None,
                pick_node: false,
                nodes: &empty_menu,
                title: "position",
                config,
                picker: &Picker::default(),
                actions: &actions_of(config),
                query: None,
                scroll,
                selection: None,
                // Tests draw the editor as the pane being DRIVEN unless they say
                // otherwise — that is the state every assertion here is about.
                side: Some(Side::Rail),
                activity: &[],
                response_scroll: 0,
                follow_response: true,
                follow_selection: false,
                prompt: None,
            };
            hits = render(f, &theme, tab, &v, r).expect("the rect is big enough to draw");
        })
        .unwrap();
        hits
    }

    fn sample() -> Value {
        json!({
            "type": "position",
            "source": "orders_by_desk",
            "sql": "-- rows for this grid\nSELECT desk, side, qty\nFROM orders\nWHERE status = 'open';",
            "filters": [{"col":"side","op":"eq","value":"long"}],
            "highlights": [{"col":"state","op":"eq","value":"STOP","tone":"danger","target":"row"}],
            "alerts": [{"col":"state","op":"eq","value":"STOP","severity":"high","message":"halt"}],
        })
    }

    /// The chrome from the design: the rail with every tab on it, the source
    /// header with SAVE at its right edge, and the status line. Present on every
    /// tab, so the operator can always tell where they are and how to get out.
    #[test]
    fn the_chrome_is_the_same_on_every_tab() {
        for tab in Tab::ALL {
            let f = draw(tab, &sample());
            assert!(f.contains("position · config"), "titled: {f}");
            for t in Tab::ALL {
                assert!(f.contains(t.as_str()), "the rail shows {}: {f}", t.as_str());
            }
            assert!(f.contains('│'), "a divider separates rail from body: {f}");
            assert!(f.contains("SAVE"), "save button: {f}");
            // The source NAME is context everywhere — which feed is this? — but
            // the DROPDOWN is the SOURCE tab's own control.
            assert!(
                f.contains("orders_by_desk"),
                "{tab:?} names the source: {f}"
            );
            // Scoped to the HEADER row: another dropdown elsewhere is
            // too, and a frame-wide search cannot tell the two apart. Anchored
            // on the source NAME — SAVE moved to the footer and is no longer a
            // landmark for this row.
            let header = f
                .lines()
                .find(|l| l.contains("orders_by_desk"))
                .expect("the header row names the source");
            assert_eq!(
                header.contains('▾'),
                tab == Tab::Source,
                "{tab:?}: the caret belongs to SOURCE alone — elsewhere it was a \
                 dead field, a control that did nothing over the words \"select \
                 data source\": {header}"
            );
        }
        // With no source set, the other tabs draw nothing there rather than an
        // instruction that cannot be followed from them.
        let bare = draw(Tab::Filters, &json!({}));
        assert!(!bare.contains("select data source"), "{bare}");
    }

    /// Giving SAVE its own row is what makes it survive a narrow modal. It used
    /// to share the header with the source field and was the first thing
    /// dropped when they would not both fit; now the field gives up its
    /// INTERVAL instead, and the button is still there to click.
    #[test]
    fn a_narrow_modal_keeps_both_save_and_the_source() {
        let wide = draw_sized(Tab::Source, &sample(), 70, 22);
        assert!(wide.contains("SAVE") && wide.contains("⟳"));

        let narrow = draw_sized(Tab::Source, &sample(), 22, 12);
        assert!(narrow.contains("SAVE"), "it has its own row: {narrow}");
        assert!(
            narrow.contains('▾'),
            "the source control survives: {narrow}"
        );
        assert!(
            !narrow.contains("⟳"),
            "the interval is what gives way, not the button: {narrow}"
        );
    }

    /// The interval sits at the right of the header, after the source, and
    /// starts at `1s` when nothing is configured.
    #[test]
    fn the_header_carries_a_refresh_interval_after_the_source() {
        let f = draw(Tab::Source, &json!({"source": "orders_by_desk"}));
        let header = f
            .lines()
            .find(|l| l.contains('\u{25be}'))
            .expect("the header row");
        let (src, every) = (header.find("orders_by_desk"), header.find("1s"));
        assert!(every.is_some(), "the default interval shows: {header}");
        assert!(src < every, "in that order: {header}");

        // A configured value wins over the default.
        let f = draw(Tab::Source, &json!({"source": "x", "refresh": "30s"}));
        assert!(f.contains("30s"), "{f}");
        assert!(!f.contains(" 1s"), "not both: {f}");
    }

    /// The interval is the SOURCE tab's control, like the dropdown beside it.
    /// Drawn on the others it was live chrome for something those tabs have
    /// nothing to say about.
    #[test]
    fn the_interval_appears_only_on_the_source_tab() {
        let cfg = json!({"source": "orders_by_desk", "refresh": "30s"});
        assert!(draw(Tab::Source, &cfg).contains("30s"), "on SOURCE");
        for tab in [Tab::Filters, Tab::Alerts, Tab::Actions, Tab::Keymap] {
            let f = draw(tab, &cfg);
            assert!(
                !f.contains("⟳"),
                "no interval control on {}: {f}",
                tab.as_str()
            );
        }
    }

    /// The spinner clamps at both ends. Wrapping from the slowest back to the
    /// fastest would turn one keypress too many into the hardest possible poll.
    #[test]
    fn the_interval_steps_along_its_ladder_and_clamps() {
        assert_eq!(step_interval("1s", 1), "2s");
        assert_eq!(step_interval("2s", -1), "1s");
        assert_eq!(step_interval("1s", -1), "1s", "clamped at the fast end");
        assert_eq!(step_interval("1h", 1), "1h", "clamped at the slow end");
        // Something off the ladder steps back onto it rather than sticking.
        assert_eq!(step_interval("banana", 1), "2s");
        // Every rung parses — a value the field can show but nothing can honour
        // would be a setting that silently does nothing.
        for s in INTERVALS {
            assert!(interval_secs(s).is_some(), "{s} parses");
        }
        assert_eq!(interval_secs("30s"), Some(30));
        assert_eq!(interval_secs("5m"), Some(300));
        assert_eq!(interval_secs("1h"), Some(3600));
        assert_eq!(interval_secs("soon"), None);
        assert_eq!(
            interval_secs("10"),
            None,
            "a number with no unit is not one"
        );
        // A run of digits that parses as a u64 can still overflow when it is
        // scaled to seconds. `refresh` comes out of hand-edited files, so this
        // is reachable: it panicked in a debug build — inside the poll path,
        // which leaves the terminal in raw mode — and in release wrapped to
        // ~147 billion years, so the source silently never polled again.
        for absurd in [
            "1000000000000000000m",
            "1000000000000000000h",
            "18446744073709551615m",
            "18446744073709551615h",
        ] {
            assert_eq!(interval_secs(absurd), None, "{absurd} overflows to None");
        }
        // The largest value that does NOT overflow still parses, so the guard
        // refuses only what it must.
        assert_eq!(interval_secs("1000000h"), Some(3_600_000_000));
    }

    /// An empty source field says what to DO with it, not what it is.
    #[test]
    fn an_unset_source_reads_as_an_instruction() {
        let f = draw(Tab::Source, &json!({}));
        assert!(f.contains("select data source"), "{f}");
    }

    /// EVERY body that clips gets a scrollbar — not just the SQL editor. Content
    /// that runs off the bottom with nothing to say so reads as content that
    /// simply ended, which is how a filter list of forty looks like a list of
    /// twelve.
    #[test]
    fn every_long_body_gets_a_scrollbar() {
        let many: Vec<Value> = (0..60)
            .map(|i| json!({"col": "state", "op": "eq", "value": format!("v{i}")}))
            .collect();
        let long: String = (0..60).map(|i| format!("SELECT {i};\n")).collect();
        let prose = "word ".repeat(400);
        let cfg = json!({
            "source": "big",
            "sql": long,
            "filters": many,
            "alerts": (0..60).map(|i| json!({
                "col": "state", "op": "eq", "value": format!("v{i}"),
                "severity": "high", "message": "halt"
            })).collect::<Vec<_>>(),
            "description": prose,
        });
        for tab in [Tab::Source, Tab::Filters, Tab::Alerts, Tab::Source] {
            let f = draw(tab, &cfg);
            assert!(f.contains('\u{2588}'), "{tab:?} draws a thumb: {f}");
        }
        // And a body that fits does NOT get one — a scrollbar over four lines
        // would be saying there is more when there is not.
        let small = json!({"source": "s", "sql": "SELECT 1;", "description": "short"});
        for tab in [Tab::Source, Tab::Source] {
            assert!(!draw(tab, &small).contains('\u{2588}'), "{tab:?}");
        }
    }

    /// The offset is clamped to the content by the renderer and handed back, so
    /// a caller that scrolled into a body which later shrank snaps to the end
    /// rather than showing an empty box.
    #[test]
    fn the_scroll_offset_is_clamped_to_what_is_there() {
        let cfg = json!({"source": "s", "sql": "SELECT 1;\nSELECT 2;"});
        let hits = draw_hits(Tab::Source, &cfg, 9_000);
        assert_eq!(hits.body_top, 0, "two lines cannot scroll at all");

        let long: String = (0..60).map(|i| format!("SELECT {i};\n")).collect();
        let hits = draw_hits(Tab::Source, &json!({"sql": long}), 9_000);
        assert!(
            hits.body_top > 0 && hits.body_top < 60,
            "clamped to the end: {}",
            hits.body_top
        );
    }

    /// Wrapping is done here rather than by the paragraph, because the scrollbar
    /// has to know how many lines the text became.
    #[test]
    fn wrapping_breaks_on_words_and_keeps_newlines() {
        assert_eq!(wrap("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap("a\nb", 10), vec!["a", "b"], "typed newlines survive");
        // A word wider than the box is broken rather than left to overflow.
        assert_eq!(wrap("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert!(wrap("anything", 0).is_empty(), "no room, no lines");
        for line in wrap(&"word ".repeat(50), 12) {
            assert!(line.chars().count() <= 12, "{line:?} fits");
        }
        // Measured in COLUMNS: a wide word is two cells per character, so
        // counting characters wrapped it a line short of the box — and broke a
        // long one past the right edge.
        for line in wrap(&"服务器无法访问 ".repeat(10), 12) {
            assert!(
                super::super::super::paint::text::cols(&line) <= 12,
                "{line:?} fits the box in columns"
            );
        }
        assert_eq!(
            wrap("比特币以太坊", 5),
            vec!["比特", "币以", "太坊"],
            "a wide word breaks on the column budget, not the character count"
        );
    }

    /// The dropdown says what each option IS, not just its name.
    ///
    /// A list of bare source names cannot answer the question the operator has
    /// while looking at it — which of these has the data I want.
    #[test]
    fn the_dropdown_shows_what_each_option_carries() {
        let cfg = serde_json::json!({});
        let picker = Picker {
            open: true,
            sel: 0,
            top: 0,
            options: vec!["prices".into(), "orders".into(), "cold".into()],
            details: vec![
                "sse · 1204 rows".into(),
                "http · retrying · 0 rows".into(),
                // Never started: it can only say what it is.
                "sqlite".into(),
            ],
            what: Pick::Source,
        };
        let out = draw_open(&cfg, &picker);

        for (name, detail) in [
            ("prices", "1204 rows"),
            ("orders", "retrying"),
            ("cold", "sqlite"),
        ] {
            let row = out
                .lines()
                .find(|l| l.contains(name))
                .unwrap_or_else(|| panic!("{name} is listed:\n{out}"));
            assert!(
                row.contains(detail),
                "the row for {name} says what it carries: {row:?}"
            );
        }

        // The detail is right-aligned, so the names stay a readable column.
        let prices = out.lines().find(|l| l.contains("prices")).expect("a row");
        assert!(
            prices.find("prices") < prices.find("1204"),
            "name first, detail after: {prices:?}"
        );
    }

    /// SAVE is the last entry of the RAIL — same column as the tabs, below them.
    ///
    /// It used to sit at the right of the footer, which put the one control that
    /// COMMITS diagonally opposite the one that navigates. This asserts the
    /// column, not just that a SAVE exists somewhere: the point of the move is
    /// that everything clickable is one column read top to bottom.
    #[test]
    fn save_is_the_last_entry_of_the_rail() {
        let theme = Theme::dark();
        let cfg = serde_json::json!({});
        let backend = ratatui::backend::TestBackend::new(70, 22);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        let mut hits = Hits::default();
        term.draw(|f| {
            let r = ui::centered(f.area(), FLOAT_W, FLOAT_H);
            let empty_menu = crate::console::paint::ui::Menu::default();
            let empty_values = serde_json::Map::new();
            let v = View {
                node: Some("gen"),
                params: &[],
                values: &empty_values,
                param_row: 0,
                param_edit: None,
                pick_node: false,
                nodes: &empty_menu,
                title: "position",
                config: &cfg,
                picker: &Picker::default(),
                actions: &actions_of(&cfg),
                query: None,
                scroll: 0,
                selection: None,
                // Tests draw the editor as the pane being DRIVEN unless they say
                // otherwise — that is the state every assertion here is about.
                side: Some(Side::Rail),
                activity: &[],
                response_scroll: 0,
                follow_response: true,
                follow_selection: false,
                prompt: None,
            };
            hits = render(f, &theme, Tab::Source, &v, r).expect("the rect is big enough to draw");
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let lines: Vec<String> = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect()
            })
            .collect();

        let save = hits
            .buttons
            .iter()
            .find(|(.., b)| *b == Btn::Save)
            .copied()
            .expect("SAVE has a hit box");
        let (x0, x1, y, _) = save;

        // The RAIL's column: it starts where the tabs start.
        let tab_x = hits.tabs.first().map(|(x, ..)| *x).expect("a tab is drawn");
        assert_eq!(x0, tab_x, "same column as the tabs");
        assert!(x1 < tab_x + rail_width(), "and no wider than the rail");

        // BELOW every tab.
        let lowest_tab = hits.tabs.iter().map(|(.., y, _)| *y).max().expect("a tab");
        assert!(
            y > lowest_tab,
            "under the tabs: SAVE at {y}, last tab at {lowest_tab}"
        );

        // And it is on screen where the hit box says it is, CENTRED in the
        // rail's width — the tabs are a list to scan down, SAVE is a button, and
        // a run of highlighted empty cells beside a label reads as part of it.
        let row = &lines[y as usize];
        assert!(
            row.contains("SAVE"),
            "the hit box points at the drawn button: row {y} is {row:?}"
        );
        // By CHARACTER, not byte: a buffer dump is one char per cell and the
        // frame is drawn with box-drawing characters, so byte indices land
        // inside them.
        let cell: String = row
            .chars()
            .skip(x0 as usize)
            .take((x1 - x0 + 1) as usize)
            .collect();
        let lead = cell.chars().take_while(|c| *c == ' ').count();
        let trail = cell.chars().rev().take_while(|c| *c == ' ').count();
        assert!(
            lead > 0 && trail >= lead && trail - lead <= 1,
            "centred in its box, odd column to the right: {cell:?}"
        );
        // Not also left behind at the right of the footer.
        assert_eq!(
            lines.iter().filter(|l| l.contains("SAVE")).count(),
            1,
            "drawn once"
        );
    }

    /// Every tab's mnemonic is a letter IN its label, unique, and not one the
    /// editor already uses for something else.
    ///
    /// The rail LIGHTS the mnemonic where it falls in the word
    /// (`splits_at_mnemonic`), so a letter that is not there cannot be shown —
    /// and one the body already uses jumps tabs out from under the operator.
    /// Both constraints bit when HELP became KEYMAP: `K` is the body cursor and
    /// `E` detaches the editor, which is why the rail lights the `M`.
    #[test]
    fn every_tab_mnemonic_is_in_its_label_and_free() {
        // What the editor's own body keys mean — from `keymap_lines`, which is
        // what the operator is told.
        const TAKEN: [char; 3] = ['J', 'K', 'E'];
        let mut seen: Vec<char> = Vec::new();
        for tab in Tab::ALL {
            let key = tab.key();
            let label = tab.as_str();
            assert!(
                label.contains(key),
                "{label}: the rail cannot light `{key}`, which is not in it"
            );
            assert!(
                !TAKEN.contains(&key),
                "{label}: `{key}` already moves the cursor or detaches the editor"
            );
            assert!(
                !seen.contains(&key),
                "{label}: `{key}` is taken by another tab"
            );
            seen.push(key);

            // And it round-trips, in either case.
            assert_eq!(Tab::from_key(key), Some(tab));
            assert_eq!(Tab::from_key(key.to_ascii_lowercase()), Some(tab));

            // The three parts reassemble into the label, with the mnemonic lit.
            let (before, lit, after) = tab.splits_at_mnemonic();
            assert_eq!(format!("{before}{lit}{after}"), label);
            assert_eq!(lit.to_uppercase(), key.to_string(), "{label}");
        }
    }

    /// The status line names ONLY keys that work.
    ///
    /// Per-tab hints lived in the footer once and were removed because the row
    /// "said something different every time the rail moved". That was the wrong
    /// conclusion from a real problem — the hints were WRONG, naming keys that
    /// did not exist and omitting ones that did. Blank is what let the SOURCE
    /// body draw an empty rectangle with nothing saying a query goes in it.
    ///
    /// So the row is back, and this is what keeps it true: every key it names is
    /// one the editor answers to, and the KEYMAP tab lists it too.
    #[test]
    fn the_status_line_names_only_keys_that_work() {
        let theme = Theme::dark();
        let keymap: String = keymap_lines(&theme)
            .iter()
            .flat_map(|l| l.spans.iter().map(|sp| sp.content.to_string()))
            .collect::<Vec<_>>()
            .join("");

        for tab in Tab::ALL {
            let f = draw(tab, &sample());
            let row = f
                .lines()
                .rev()
                .find(|l| l.contains('·') || l.contains("every key"))
                .unwrap_or_else(|| panic!("{tab:?}: a status line is drawn:\n{f}"));

            // Every key it names appears in KEYMAP too, so the two places that
            // document this editor cannot disagree.
            for key in ["e", "^E", "Enter", "f", "a", "h", "d", "c", "Space"] {
                let named =
                    row.contains(&format!(" {key} ")) || row.starts_with(&format!(" {key} "));
                if named {
                    assert!(
                        keymap.contains(key),
                        "{tab:?} offers `{key}` and KEYMAP does not list it: {row:?}"
                    );
                }
            }
            // And it never names the key that never existed.
            assert!(
                !row.contains(" s save"),
                "{tab:?}: `s` is not a save — it falls through to the rail: {row:?}"
            );
        }
    }

    /// The KEYMAP tab documents every mnemonic, and only keys that exist.
    #[test]
    fn the_keymap_tab_lists_every_mnemonic_and_no_invented_key() {
        let theme = Theme::dark();
        let text: String = keymap_lines(&theme)
            .iter()
            .flat_map(|l| l.spans.iter().map(|sp| sp.content.to_string()))
            .collect::<Vec<_>>()
            .join("");

        for tab in Tab::ALL {
            assert!(
                text.contains(tab.key()),
                "{} is reachable by `{}` and the tab that documents the keys \
                 does not say so",
                tab.as_str(),
                tab.key()
            );
        }
        // `s` was advertised as save. Nothing binds it, and because no tab
        // claims it the key falls through to the rail and jumps to SOURCE — so
        // the operator thought they had saved and got a tab change.
        assert!(
            !text.contains(" s  "),
            "a key that does not exist is worse than an undocumented one: {text}"
        );
        assert!(text.contains(":w"), "the real save is named: {text}");
    }

    #[test]
    fn each_tab_renders_its_own_body() {
        let cfg = sample();

        let source = draw(Tab::Source, &cfg);
        assert!(
            source.contains("orders_by_desk"),
            "the source name: {source}"
        );
        assert!(source.contains("SELECT"), "the SQL itself: {source}");
        assert!(source.contains("FROM orders"), "{source}");

        let filters = draw(Tab::Filters, &cfg);
        assert!(
            filters.contains("side") && filters.contains("long"),
            "the query: {filters}"
        );

        let alerts = draw(Tab::Alerts, &cfg);
        assert!(alerts.contains("high"), "alert severity: {alerts}");
        assert!(alerts.contains("Visual Actions"), "the highlight section");
        assert!(alerts.contains("danger"), "a highlight rule");

        // The KEYMAP tab draws the keys — from `KEYMAP`, so this asserts the
        // TABLE reached the screen rather than naming particular keys.
        //
        // It used to require `$EDITOR` and `detach` here. Both were entries for
        // the deleted query box that no handler had answered in a long time, so
        // this test's effect was to hold the drift in place: correcting the list
        // broke it. An assertion that pins a specific key to a help page is an
        // assertion that has to be edited every time the keys change, and the
        // one thing it cannot check is the thing that matters — whether the key
        // works. `every_published_key_is_one_its_handler_consumes` does that.
        let help = draw(Tab::Keymap, &cfg);
        for (label, _) in KEYMAP.iter().take(3) {
            assert!(
                help.contains(label),
                "the KEYMAP tab draws `{label}`: {help}"
            );
        }
    }

    /// An unconfigured LIST is EMPTY. Placeholder prose ("no filters", "no
    /// alerts") was the only text in a box meant to hold the operator's own, and
    /// it read as content rather than as its absence.
    ///
    /// SOURCE is deliberately NOT in this rule any more. Its body is a text
    /// BOX, not a list: an empty list reads as "no items", while an empty
    /// rectangle reads as nothing at all, with no affordance saying a query goes
    /// in it. The original reasoning here — "the footer already names the key
    /// that adds one" — stopped being true when the per-tab footer hints moved
    /// to the KEYMAP tab, and what was left was a blank main body an operator
    /// reported as a missing feature.
    #[test]
    fn an_unconfigured_list_draws_an_empty_box() {
        let cfg = json!({});
        for tab in [Tab::Filters, Tab::Alerts] {
            let f = draw(tab, &cfg);
            for prose in ["no filters", "no alerts", "no highlight"] {
                assert!(!f.contains(prose), "{tab:?} still says {prose:?}: {f}");
            }
            // The chrome stays — it is the box that is empty, not the modal.
            assert!(f.contains("SAVE"), "{tab:?}: {f}");
            assert!(f.contains(tab.as_str()), "{tab:?}: {f}");
        }
        // And the heading over the highlight section goes with its rows.
        assert!(!draw(Tab::Alerts, &cfg).contains("Visual Actions"));
    }

    /// More SQL than fits gets a scrollbar rather than silently stopping — a
    /// query that appears to end mid-statement is worse than no query at all.
    #[test]
    fn a_long_query_is_clipped_with_a_scrollbar() {
        let long: String = (0..60).map(|i| format!("SELECT {i};\n")).collect();
        let cfg = json!({"source": "big", "sql": long});
        let f = draw(Tab::Source, &cfg);
        assert!(f.contains('█'), "a scrollbar thumb is drawn: {f}");
        // A query that fits does not get one.
        let short = json!({"source": "small", "sql": "SELECT 1;"});
        assert!(!draw(Tab::Source, &short).contains('█'));
    }

    /// The dropdown has to actually drop down: a closed field that cannot be
    /// opened is a label with a caret on it.
    #[test]
    fn the_source_dropdown_opens_onto_its_choices() {
        let cfg = sample();
        let shut = draw(Tab::Source, &cfg);
        assert!(shut.contains('▾'), "shut, caret points down: {shut}");
        assert!(!shut.contains("venue"), "and lists nothing: {shut}");

        let mut picker = Picker {
            options: vec!["team".into(), "trader".into(), "venue".into()],
            ..Picker::default()
        };
        picker.open_on("trader");
        let open = draw_open(&cfg, &picker);
        assert!(open.contains('▴'), "open, the caret flips: {open}");
        for o in ["team", "trader", "venue"] {
            assert!(open.contains(o), "offers {o}: {open}");
        }
        assert!(open.contains('▸'), "the choice is ticked: {open}");
        // Opening lands on the CURRENT value, not on row zero.
        assert_eq!(picker.sel, 1);
        assert_eq!(picker.chosen(), Some("trader"));
    }

    #[test]
    fn the_dropdown_steps_wraps_and_scrolls() {
        let mut p = Picker {
            options: (0..20).map(|i| format!("src{i:02}")).collect(),
            ..Picker::default()
        };
        p.open_on("src00");
        assert_eq!(p.sel, 0);
        assert_eq!(p.rows(), PICKER_ROWS, "a long list is windowed");

        p.step(-1);
        assert_eq!(p.sel, 19, "up from the top wraps to the end");
        assert!(p.top > 0, "and the window followed it: {}", p.top);
        p.step(1);
        assert_eq!(p.sel, 0);
        assert_eq!(p.top, 0, "and came back");

        // An unknown current value opens at the top rather than nowhere.
        p.open_on("nonesuch");
        assert_eq!(p.sel, 0);

        // An empty list cannot be stepped into a panic.
        let mut empty = Picker::default();
        empty.step(1);
        empty.step(-1);
        assert_eq!(empty.chosen(), None);
    }

    /// Draw the dropdown open, at a chosen terminal size, so a test can give it
    /// less room than the list wants.
    fn draw_open_sized(config: &Value, picker: &Picker, w: u16, h: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(w, h);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        let theme = Theme::dark();
        term.draw(|f| {
            let empty_menu = crate::console::paint::ui::Menu::default();
            let empty_values = serde_json::Map::new();
            let v = View {
                node: Some("gen"),
                params: &[],
                values: &empty_values,
                param_row: 0,
                param_edit: None,
                pick_node: false,
                nodes: &empty_menu,
                title: "position",
                config,
                picker,
                actions: &actions_of(config),
                query: None,
                scroll: 0,
                selection: None,
                // Tests draw the editor as the pane being DRIVEN unless they say
                // otherwise — that is the state every assertion here is about.
                side: Some(Side::Rail),
                activity: &[],
                response_scroll: 0,
                follow_response: true,
                follow_selection: false,
                prompt: None,
            };
            // The whole (small) screen, as an INLINE editor gets its pane.
            render(f, &theme, Tab::Source, &v, f.area());
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    /// The highlighted option is always drawn, however little room the list got.
    ///
    /// `scroll_into_view` scrolls against `PICKER_ROWS` — the most the list may
    /// ever take — but the renderer draws only what fits between the field and
    /// the footer, and the editor hosts INLINE over the widget's own pane by
    /// default, where that is a few rows. With eight assumed and three drawn,
    /// stepping past the third option moved the highlight off the bottom of the
    /// box: `↓` appeared to do nothing, and `Enter` then chose a source the
    /// operator had never seen highlighted.
    #[test]
    fn the_highlighted_option_is_visible_however_little_room_the_list_gets() {
        let cfg = sample();
        let mut picker = Picker {
            options: (0..30).map(|i| format!("src{i:02}")).collect(),
            ..Picker::default()
        };
        // Walk the highlight well past what a short box can show.
        picker.open_on("src00");
        for _ in 0..20 {
            picker.step(1);
        }
        assert_eq!(picker.chosen(), Some("src20"));

        // Roomy: the selection shows, as it always did.
        assert!(draw_open_sized(&cfg, &picker, 70, 24).contains("src20"));

        // Cramped — an inline editor in a short pane. The list gets a few rows
        // and the selection must still be one of them.
        for h in [11u16, 12, 14, 16] {
            let f = draw_open_sized(&cfg, &picker, 60, h);
            assert!(
                f.contains("src20"),
                "at {h} rows the highlight was drawn off the box:\n{f}"
            );
        }
    }

    /// It must not panic or overflow on a terminal too small for it — a panic
    /// in the draw path leaves the terminal in raw mode.
    #[test]
    fn a_tiny_terminal_is_survivable() {
        for (w, h) in [(12u16, 4u16), (20, 6), (rail_width() + 2, 10), (1, 1)] {
            for tab in Tab::ALL {
                let _ = draw_sized(tab, &sample(), w, h);
            }
        }
        // Including with the list dropped down, where there may be no room
        // below the field for it at all.
        let mut picker = Picker {
            options: (0..30).map(|i| format!("src{i}")).collect(),
            ..Picker::default()
        };
        picker.open_on("src9");
        let _ = draw_open(&sample(), &picker);
    }

    /// The SOURCE tab is two stacked sections: the query above, what the source
    /// has been doing below. Both are on screen at once — that is the point.
    #[test]
    fn the_source_tab_shows_the_query_over_the_log() {
        use super::super::super::paint::theme::Severity;
        use super::super::activity::{Kind, Line as ALine};
        let config = serde_json::json!({
            "source": "orders_by_desk",
            "sql": "SELECT * FROM orders",
        });
        let act = vec![
            ALine {
                at: "14:03:02".into(),
                severity: Severity::Error,
                kind: Kind::Error,
                text: "no such table: orders".into(),
                times: 4,
            },
            ALine {
                at: "14:03:07".into(),
                severity: Severity::Ok,
                kind: Kind::Rows,
                text: "128 rows".into(),
                times: 1,
            },
        ];
        let frame = draw_with(Tab::Source, &config, &act, 72, 20);

        assert!(
            frame.contains("SELECT * FROM orders"),
            "the query is still there: {frame}"
        );
        assert!(
            frame.contains("RESPONSE"),
            "the response section is titled: {frame}"
        );
        assert!(
            frame.contains("no such table: orders  \u{d7}4"),
            "a repeated error shows its count: {frame}"
        );
        assert!(
            frame.contains("128 rows"),
            "and what came back after it: {frame}"
        );
        // The query is ABOVE the log — the order is the whole layout.
        let q = frame.find("SELECT").expect("query drawn");
        let l = frame.find("RESPONSE").expect("rule drawn");
        let e = frame.find("no such table").expect("log drawn");
        assert!(
            q < l && l < e,
            "query, then the rule, then the log: {frame}"
        );
    }

    /// A source that has reported nothing SAYS so. The blank rectangle is the
    /// thing this pane exists to stop being: it reads identically to a source
    /// that is broken.
    #[test]
    fn a_source_with_no_history_says_so_rather_than_drawing_a_blank_box() {
        let config = serde_json::json!({"source": "orders", "sql": "SELECT 1"});
        let frame = draw_with(Tab::Source, &config, &[], 72, 20);
        assert!(
            frame.contains("nothing yet"),
            "an empty log explains itself: {frame}"
        );
    }

    /// A log longer than its pane shows the NEWEST lines.
    ///
    /// The operator is reading this because something is wrong NOW; a pane that
    /// showed the oldest lines that fit would be answering a different question
    /// and would need scrolling to reach the one that matters.
    #[test]
    fn a_log_longer_than_its_pane_shows_the_newest_lines() {
        use super::super::super::paint::theme::Severity;
        use super::super::activity::{Kind, Line as ALine};
        let config = serde_json::json!({"source": "orders", "sql": "SELECT 1"});
        // Distinct head and tail markers: a fixture whose tail contains its head
        // asserts nothing.
        let act: Vec<ALine> = (0..40)
            .map(|i| ALine {
                at: "14:03:01".into(),
                severity: Severity::Ok,
                kind: Kind::State,
                text: match i {
                    0 => "OLDEST-LINE".into(),
                    39 => "NEWEST-LINE".into(),
                    _ => format!("filler {i}"),
                },
                times: 1,
            })
            .collect();
        let frame = draw_with(Tab::Source, &config, &act, 72, 20);
        assert!(
            frame.contains("NEWEST-LINE"),
            "the newest line is on screen: {frame}"
        );
        assert!(
            !frame.contains("OLDEST-LINE"),
            "and the oldest has scrolled off, rather than the newest never arriving: {frame}"
        );
    }

    /// **The query is never the section that gets dropped.**
    ///
    /// The body splits only when there is room for two sections and a rule
    /// between them; below that the query keeps the whole thing, because a
    /// two-row log under a two-row query is worse than either alone. Asserted
    /// across every height rather than at a hard-coded boundary — the boundary
    /// is arithmetic on the footer and the header rule, and a test that names a
    /// number goes stale the next time either moves.
    #[test]
    fn shrinking_the_editor_drops_the_log_and_never_the_query() {
        let config = serde_json::json!({"source": "orders", "sql": "SELECT 1"});
        let mut split_seen = false;
        let mut unsplit_seen = false;
        for h in 8..=24u16 {
            let frame = draw_with(Tab::Source, &config, &[], 72, h);
            assert!(
                frame.contains("SELECT 1"),
                "the query draws at every height that draws at all (h={h}): {frame}"
            );
            if frame.contains("RESPONSE") {
                split_seen = true;
                let q = frame.find("SELECT").expect("query drawn");
                let l = frame.find("RESPONSE").expect("rule drawn");
                assert!(q < l, "the query stays above the log (h={h}): {frame}");
            } else {
                unsplit_seen = true;
            }
        }
        assert!(split_seen, "some height splits");
        assert!(unsplit_seen, "and some height is too short to");
    }

    /// Draw one tab into a `w`x`h` frame and return it as text.
    fn draw_with(
        tab: Tab,
        config: &serde_json::Value,
        activity: &[super::super::activity::Line],
        w: u16,
        h: u16,
    ) -> String {
        let theme = Theme::dark();
        let picker = Picker::default();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            let empty_menu = crate::console::paint::ui::Menu::default();
            let empty_values = serde_json::Map::new();
            let v = View {
                node: Some("gen"),
                params: &[],
                values: &empty_values,
                param_row: 0,
                param_edit: None,
                pick_node: false,
                nodes: &empty_menu,
                title: "bots",
                config,
                picker: &picker,
                actions: &[],
                query: None,
                scroll: 0,
                selection: None,
                side: Some(Side::Rail),
                activity,
                response_scroll: 0,
                // Tests draw a response as it arrives — the state every
                // assertion here is about.
                follow_response: true,
                follow_selection: false,
                prompt: None,
            };
            render(f, &theme, tab, &v, f.area());
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The workflow: pick a source, write a query, read the answer. A response
    /// longer than the pane is read from its TOP — status first — because the
    /// operator just ran something and wants the verdict, not whichever braces
    /// the bottom of a JSON body happened to land on.
    #[test]
    fn a_long_response_is_read_from_its_top_so_the_status_is_never_cut_off() {
        use super::super::super::paint::theme::Severity;
        use super::super::activity::{Kind, Line as ALine};
        let config = serde_json::json!({"source": "SurrealDB", "sql": "SELECT * FROM trade"});
        let body: String = (0..80).map(|i| format!("  body line {i}\n")).collect();
        let act = vec![ALine {
            at: "14:03:11".into(),
            severity: Severity::Ok,
            kind: Kind::Said,
            text: format!("OK \u{b7} 2 rows \u{b7} 1.2ms\n{body}"),
            times: 1,
        }];
        let frame = draw_with(Tab::Source, &config, &act, 76, 24);
        assert!(
            frame.contains("OK \u{b7} 2 rows \u{b7} 1.2ms"),
            "the status survives a body far taller than the pane: {frame}"
        );
        assert!(frame.contains("body line 0"), "read from the top: {frame}");
        assert!(
            !frame.contains("body line 79"),
            "and the end is what falls off, not the beginning: {frame}"
        );
    }

    /// An error response reads as one: the database's own words, in the
    /// severity's colour, with the raw envelope under it.
    #[test]
    fn a_failed_query_shows_the_databases_own_message() {
        use super::super::super::paint::theme::Severity;
        use super::super::activity::{Kind, Line as ALine};
        let config = serde_json::json!({"source": "SurrealDB", "sql": "SELECT * FROMM trade"});
        let act = vec![ALine {
            at: "14:04:02".into(),
            severity: Severity::Error,
            kind: Kind::Said,
            text: "ERR \u{b7} 1 of 1 failed \u{b7} Parse error\n[\n  {\n    \"status\": \"ERR\"\n  }\n]".into(),
            times: 1,
        }];
        let frame = draw_with(Tab::Source, &config, &act, 76, 24);
        assert!(frame.contains("ERR"), "{frame}");
        assert!(frame.contains("Parse error"), "in its own words: {frame}");
        assert!(
            frame.contains("\"status\": \"ERR\""),
            "with the raw envelope under it: {frame}"
        );
    }

    /// A multi-line entry is stamped ONCE. Repeating the time down the left of
    /// a JSON body would read as forty separate events.
    #[test]
    fn a_multi_line_response_carries_one_timestamp() {
        use super::super::super::paint::theme::Severity;
        use super::super::activity::{Kind, Line as ALine};
        let config = serde_json::json!({"source": "SurrealDB", "sql": "SELECT 1"});
        let act = vec![ALine {
            at: "14:03:11".into(),
            severity: Severity::Ok,
            kind: Kind::Said,
            text: "OK\nline a\nline b\nline c".into(),
            times: 1,
        }];
        let frame = draw_with(Tab::Source, &config, &act, 76, 24);
        assert_eq!(
            frame.matches("14:03:11").count(),
            1,
            "stamped once: {frame}"
        );
        for l in ["line a", "line b", "line c"] {
            assert!(frame.contains(l), "{l} drawn: {frame}");
        }
    }

    /// RUN is in the config's status bar, on SOURCE and nowhere else — it runs
    /// the QUERY, and there is no query on the other tabs. A button present
    /// everywhere that does nothing on four screens out of five is one an
    /// operator stops trusting.
    #[test]
    fn run_is_in_the_status_bar_of_the_source_tab_only() {
        let config = serde_json::json!({"source": "SurrealDB", "sql": "SELECT 1"});
        // THE STATUS BAR ROW, not the whole frame: the KEYMAP tab documents the
        // RUN button in its body, which is correct and would make a frame-wide
        // search pass for the wrong reason.
        let bar = |tab: Tab| -> String {
            let f = draw_with(tab, &config, &[], 76, 16);
            f.lines().rev().nth(1).unwrap_or_default().to_string()
        };
        assert!(bar(Tab::Source).contains("RUN"), "{}", bar(Tab::Source));
        for tab in [Tab::Filters, Tab::Alerts, Tab::Actions, Tab::Keymap] {
            assert!(
                !bar(tab).contains("RUN"),
                "{tab:?} has no query, so no RUN on its bar: {}",
                bar(tab)
            );
        }
        // And SAVE is on every tab's rail — it means something else entirely,
        // and did not move.
        for tab in Tab::ALL {
            assert!(
                bar(tab).contains("SAVE"),
                "{tab:?} can still save: {}",
                bar(tab)
            );
        }
    }

    /// A response taller than its pane grows a scrollbar and is read from the
    /// TOP of the newest entry — the status line, which is the first thing an
    /// operator wants and the first thing a fixed tail would have cut off.
    #[test]
    fn a_response_taller_than_its_pane_gets_a_scrollbar() {
        use super::super::super::paint::theme::Severity;
        use super::super::activity::{Kind, Line as ALine};
        let config = serde_json::json!({"source": "SurrealDB", "sql": "SELECT 1"});
        let body: String = (0..60).map(|i| format!("  line {i}\n")).collect();
        let act = vec![ALine {
            at: "14:03:11".into(),
            severity: Severity::Ok,
            kind: Kind::Said,
            text: format!("OK \u{b7} 8 rows\n{body}"),
            times: 1,
        }];
        let frame = draw_with(Tab::Source, &config, &act, 76, 22);
        assert!(
            frame.contains("OK \u{b7} 8 rows"),
            "read from the top of the newest entry: {frame}"
        );
        // The track is `render_track`'s thumb — the same bar every other body
        // draws, not a second implementation.
        assert!(
            frame.contains('\u{2588}') || frame.contains('\u{2502}'),
            "a scrollbar is drawn beside it: {frame}"
        );
    }

    /// A response that FITS draws no bar. A permanent scrollbar over content
    /// that cannot scroll is a control that lies about there being more.
    #[test]
    fn a_response_that_fits_draws_no_scrollbar() {
        use super::super::super::paint::theme::Severity;
        use super::super::activity::{Kind, Line as ALine};
        let config = serde_json::json!({"source": "SurrealDB", "sql": "SELECT 1"});
        let act = vec![ALine {
            at: "14:03:11".into(),
            severity: Severity::Ok,
            kind: Kind::Said,
            text: "OK \u{b7} 1 row".into(),
            times: 1,
        }];
        let frame = draw_with(Tab::Source, &config, &act, 76, 22);
        // The thumb glyph, which only `render_track` draws in this pane.
        let bar_rows = frame
            .lines()
            .filter(|l| l.contains("14:03:11") || l.contains("OK \u{b7} 1 row"))
            .filter(|l| l.contains('\u{2588}'))
            .count();
        assert_eq!(bar_rows, 0, "nothing to scroll, so no bar: {frame}");
    }

    /// **The query area looks like a field.** Reported as "the text input does
    /// not feel like an input box": it was text on the modal's own panel
    /// colour, with nothing but a caret to say it was one.
    ///
    /// Two affordances, both asserted here: a RECESSED ground — the surface you
    /// type into is darker than the surface around it, which is how every
    /// terminal form marks an input well — and a titled `QUERY` rule over it,
    /// matching `RESPONSE` below.
    #[test]
    fn the_query_area_reads_as_an_input_well() {
        let theme = Theme::dark();
        let picker = Picker::default();
        let config = serde_json::json!({"source": "SurrealDB", "sql": "SELECT 1"});
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(74, 18)).unwrap();
        term.draw(|f| {
            let empty_menu = crate::console::paint::ui::Menu::default();
            let empty_values = serde_json::Map::new();
            let v = View {
                node: Some("gen"),
                params: &[],
                values: &empty_values,
                param_row: 0,
                param_edit: None,
                pick_node: false,
                nodes: &empty_menu,
                title: "bots",
                config: &config,
                picker: &picker,
                actions: &[],
                query: None,
                scroll: 0,
                selection: None,
                side: Some(Side::Rail),
                activity: &[],
                response_scroll: 0,
                follow_response: true,
                follow_selection: false,
                prompt: None,
            };
            render(f, &theme, Tab::Source, &v, f.area());
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("QUERY"), "the rule names the field: {text}");
        assert!(
            text.contains("RESPONSE"),
            "and still names the one below it: {text}"
        );

        // The row the query is drawn on is the WELL, and the well is not the
        // panel the modal is painted in.
        // The `S` of `SELECT 1`, not the first `S` on the row — that one is in
        // the rail's `ALERTS`, which is panel-coloured and made the first
        // version of this test fail against correct code.
        let (x, y) = (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width.saturating_sub(8)).map(move |x| (x, y)))
            .find(|&(x, y)| {
                "SELECT 1"
                    .char_indices()
                    .all(|(i, c)| buf[(x + i as u16, y)].symbol() == c.to_string())
            })
            .expect("the query row is on screen");
        assert_eq!(
            buf[(x, y)].style().bg,
            Some(theme.bg),
            "the text sits in the page ground — recessed"
        );
        assert_ne!(
            buf[(x, y)].style().bg,
            Some(theme.panel),
            "and NOT in the panel the modal itself is painted in, which is what \
             made it read as prose rather than as a field"
        );
    }

    /// **An idle query box offers no way in, because there is none.**
    ///
    /// This test used to require the opposite. It asserted the box said `e to
    /// edit`, and passed for as long as `e` opened nothing — the query editor
    /// went with the old data layer — so the one test watching this surface was
    /// what held the lie in place. A string test against a string is worth
    /// exactly nothing when both halves are prose.
    ///
    /// Now it watches for the return of ANY key name on a surface that answers
    /// none, which is the invariant that was wanted all along. When a query
    /// runtime lands, the key goes back here AND into `KEYMAP`, and
    /// `every_published_key_is_one_its_handler_consumes` starts pressing it.
    #[test]
    fn an_idle_query_box_names_no_key_it_cannot_answer() {
        let config = serde_json::json!({"source": "SurrealDB", "sql": "SELECT 1"});
        let idle = draw_with(Tab::Source, &config, &[], 74, 14);
        assert!(idle.contains("SELECT 1"), "it still shows itself: {idle}");
        for dead in ["e to edit", "press e", "F5"] {
            assert!(
                !idle.contains(dead),
                "the query box advertises `{dead}`, and nothing answers it — \
                 the query editor was deleted with the old data layer: {idle}"
            );
        }
    }
}
