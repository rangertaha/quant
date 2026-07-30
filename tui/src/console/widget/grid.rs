//! The **Grid** — the shared interaction substrate for anything tabular.
//!
//! The grid owns all interaction over a table: modes, cursor, scroll, search,
//! column visibility, and highlight rules. It is deliberately the ONLY place
//! those live, because that is what makes every tabular pane behave the same —
//! when each producer of rows carried its own cursor and its own search, they
//! disagreed, and an operator learned the console one pane at a time.
//!
//! **Nothing drives it right now.** The widget layer that used to hand it
//! columns and rows each frame was deleted with the rest of the data layer; the
//! `Pane` + `View` of `docs/planning/console-plugins.md` §6 is what will hand
//! them over next, and it is designed, not built. The grid is kept whole and
//! kept tested in the meantime: it never depended on where rows came from, and
//! it is the piece the replacement is meant to plug into rather than re-derive.
//!
//! State split, and it is the reason the grid survives a producer swap: whoever
//! drives it rebuilds `columns`/`rows` from scratch each call (pure), while the
//! grid keeps the *interaction* state (mode, cursor, search, config) across
//! refreshes. `handle_key` mutates it, `render` reads it. Scroll offsets are
//! derived from the cursor + area each render, so there is no scroll state to
//! keep in sync.

use std::collections::BTreeSet;

use serde_json::Value;

use super::super::input::keys::KeyTable;
use super::super::input::trie::Chord;
use super::super::paint::row::{Align, Cell, Row, Tone};
use crossterm::event::KeyCode;

/// A grid column: a data key plus how to present it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub key: String,
    pub title: String,
    pub align: Align,
}

/// One cell of a grid row: display text plus the host's semantic tone (e.g.
/// `RUNNING` → ok). The grid overlays cursor/selection/highlight tones on top.
///
/// A cell may also carry the NUMBER it renders. Rules (`filters`, `highlights`,
/// `alerts`) compare against that number when it is there, because comparing
/// the RENDERING is wrong in a way that looks right: `total_return: 0.021`
/// renders as `+2.10%`, which does not parse as a float, so `return lt 0` fell
/// through to bytewise ordering — where `'+'` sorts below `'0'` — and matched
/// every profitable run. Formatting is presentation; comparison is data.
#[derive(Debug, Clone, PartialEq)]
pub struct GridCell {
    pub text: String,
    pub tone: Tone,
    /// The value this cell renders, when it renders one. `None` for text.
    pub num: Option<f64>,
}

impl GridCell {
    pub fn text(s: impl Into<String>) -> GridCell {
        GridCell {
            text: s.into(),
            tone: Tone::Text,
            num: None,
        }
    }
    pub fn toned(mut self, tone: Tone) -> GridCell {
        self.tone = tone;
        self
    }
    /// Declare the number behind the text, in the units the text shows: a cell
    /// reading `+2.10%` carries `2.10`, so an operator writing `return lt 0`
    /// gets the comparison they can see.
    pub fn valued(mut self, v: f64) -> GridCell {
        self.num = Some(v);
        self
    }
}

/// Read a number out of display text: `+2.10%`, `$1,200.00`, `-3` all parse.
///
/// The safety net under [`GridCell::valued`], for cells whose host has not
/// declared a value (a JSON source). Strips the decorations
/// a formatter adds — sign prefix aside, currency, thousands separators, a
/// trailing percent or unit-free suffix is NOT stripped, because `12ms` and
/// `12` are not the same quantity and guessing is how units silently disagree.
fn numeric(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let t = t.strip_prefix('+').unwrap_or(t);
    let t = t.strip_suffix('%').unwrap_or(t);
    let t = t.replace(['$', ','], "");
    t.parse::<f64>().ok()
}

/// One data row: a stable identity and one cell per column (parallel to the
/// host's column order).
///
/// `PartialEq` but not `Eq`: a cell carries the float it renders, and float
/// equality is partial. Nothing keys a set or a map on a row.
#[derive(Debug, Clone, PartialEq)]
pub struct GridRow {
    /// Stable identity of the row (used for visual-mode selection/submit).
    pub key: String,
    pub cells: Vec<GridCell>,
}

/// The interaction mode of a grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    /// Row selection: `j`/`k` extend, `y`/`Enter` submit.
    Visual,
    /// In-widget config editor (column show/hide; more categories to come).
    Edit,
}

/// What the grid is currently marking — the axis the operator last moved along.
///
/// A grid has two cursors, a row and a column, and drawing both at once puts a
/// cross on the screen and two answers to "what am I on". So the axis you MOVE
/// is the axis that shows: `↑`/`↓` mark the row, `←`/`→` mark the column, and
/// `Esc` marks neither.
///
/// [`Grid::selected_key`] answers `None` under [`Highlight::None`], which is
/// what makes clearing it safe: a host's row actions (the records widget's
/// `e`/`d`) act on the SELECTION, so no selection means no action, rather than
/// an invisible cursor that `d` would still delete from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Highlight {
    /// Nothing is marked — `Esc`.
    None,
    /// The cursor row, drawn as a full-width bar.
    Row,
    /// The cursor column, drawn down the grid.
    Col,
}

/// The result of routing a key to the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridEvent {
    /// The grid handled the key.
    Consumed,
    /// The grid did not handle it (let the tile layer see it).
    Ignored,
    /// Visual-mode submit: the selected row keys, to hand to a host action.
    Submit(Vec<String>),
    /// `Enter` on a selection with actions available: open the menu over these
    /// rows (or this column).
    ///
    /// Separate from `Submit` because they mean different things to the host —
    /// `Submit` is "do the one thing this widget does with rows", `Act` is "ask
    /// the operator which of several".
    Act {
        keys: Vec<String>,
        column: Option<String>,
    },
    /// Edit-mode config change: the grid's config keys (`hidden`/`columns`/
    /// `highlights`) to merge into the widget's persisted config.
    ConfigChanged(Value),
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Normal => "normal",
            Mode::Visual => "visual",
            Mode::Edit => "edit",
        }
    }
}

/// A comparison operator for highlight rules (and, later, filters/alerts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    Contains,
    Gt,
    Lt,
}

impl Op {
    fn parse(s: &str) -> Option<Op> {
        Some(match s {
            "eq" | "=" | "==" => Op::Eq,
            "ne" | "!=" => Op::Ne,
            "contains" | "~" => Op::Contains,
            "gt" | ">" => Op::Gt,
            "lt" | "<" => Op::Lt,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Op::Eq => "eq",
            Op::Ne => "ne",
            Op::Contains => "contains",
            Op::Gt => "gt",
            Op::Lt => "lt",
        }
    }

    /// Evaluate `cell <op> value`.
    ///
    /// `contains` is a text question and stays on the text. `gt`/`lt` are
    /// ordering questions and take the cell's VALUE where there is one (see
    /// [`GridCell`]), then the number its text parses as, and only then fall
    /// back to lexicographic order — which is meaningful for `id gt r5` and
    /// meaningless for a formatted number, hence the two attempts before it.
    ///
    /// `eq`/`ne` are text questions FIRST — an operator filtering
    /// `state = RUNNING` means the word — and then, if the text did not match,
    /// a numeric one against the cell's declared value. A column of prices
    /// renders `60000.00` while declaring `60000`, so `close eq 60000` matched
    /// nothing at all: the operator can see the number they typed and the
    /// filter disagrees with their eyes.
    ///
    /// In that order, and against the DECLARED value only, so this can never
    /// take a match away. Numeric-first would: a cell declaring
    /// `0.30000000000000004` and rendering `0.30` matches `eq 0.30` on the text
    /// and would fail on the float. And parsing the cell's TEXT here would
    /// widen `eq` to make `007` equal `7`, which is not what an operator
    /// filtering an identifier means.
    fn test(self, cell: &GridCell, value: &str) -> bool {
        let (c, v) = (cell.text.trim(), value.trim());
        // The same number, as the cell DECLARED it rather than as it drew it.
        let same_number =
            || matches!((cell.num, numeric(v)), (Some(a), Some(b)) if (a - b).abs() < f64::EPSILON);
        match self {
            Op::Eq => c == v || same_number(),
            Op::Ne => !(c == v || same_number()),
            Op::Contains => c.to_lowercase().contains(&v.to_lowercase()),
            Op::Gt | Op::Lt => match (cell.num.or_else(|| numeric(c)), numeric(v)) {
                (Some(a), Some(b)) => {
                    if self == Op::Gt {
                        a > b
                    } else {
                        a < b
                    }
                }
                _ => {
                    if self == Op::Gt {
                        c > v
                    } else {
                        c < v
                    }
                }
            },
        }
    }
}

/// A highlight rule: rows/cells where `col <op> value` take `tone`.
#[derive(Debug, Clone)]
pub struct Rule {
    pub col: String,
    pub op: Op,
    pub value: String,
    pub tone: Tone,
    /// `true` tones the whole row, `false` only the matching cell.
    pub whole_row: bool,
}

/// A tone name, or `None` if it is not one.
///
/// `Option`, not a `Tone::Text` fallback. It used to return the fallback and
/// every caller had to REMEMBER to test for it: `parse_highlight_expr` did, and
/// `parse_rule` — the reader for the same rules coming from a CONFIG FILE — did
/// not. So `tone = "green"` parsed successfully, was never routed to `unparsed`,
/// raised no notice, and highlighted the matching rows with `Tone::Text`, which
/// STRIPS the tone the host had given them: the rule did the visible opposite of
/// what it said. Then the next unrelated edit rewrote it to `tone = "text"` and
/// the operator's word was gone from the file.
///
/// With an `Option` the mistake is not expressible — a caller must say what an
/// unknown tone means, and both now say "not a rule".
fn parse_tone(s: &str) -> Option<Tone> {
    match s.to_ascii_lowercase().as_str() {
        "muted" => Some(Tone::Muted),
        "ok" | "good" => Some(Tone::Ok),
        "warn" | "caution" => Some(Tone::Warn),
        "danger" | "bad" | "error" => Some(Tone::Danger),
        _ => None,
    }
}

fn tone_str(tone: Tone) -> &'static str {
    match tone {
        Tone::Muted => "muted",
        Tone::Ok => "ok",
        Tone::Warn => "warn",
        Tone::Danger => "danger",
        _ => "text",
    }
}

fn rule_json(rule: &Rule) -> Value {
    serde_json::json!({
        "col": rule.col,
        "op": rule.op.as_str(),
        "value": rule.value,
        "tone": tone_str(rule.tone),
        "target": if rule.whole_row { "row" } else { "cell" },
    })
}

/// A row filter: rows are kept only where `col <op> value` (all filters AND).
#[derive(Debug, Clone)]
pub struct Filter {
    pub col: String,
    pub op: Op,
    pub value: String,
}

fn filter_json(f: &Filter) -> Value {
    serde_json::json!({ "col": f.col, "op": f.op.as_str(), "value": f.value })
}

fn parse_filter(v: &Value) -> Option<Filter> {
    Some(Filter {
        col: v.get("col")?.as_str()?.to_string(),
        op: Op::parse(v.get("op").and_then(Value::as_str).unwrap_or("eq"))?,
        value: json_value_str(v.get("value")),
    })
}

/// An alert rule: a matching row raises an alert. Firing is a later stage; here
/// the rules are edited and persisted.
#[derive(Debug, Clone)]
pub struct Alert {
    pub col: String,
    pub op: Op,
    pub value: String,
    pub severity: String,
    pub message: String,
}

fn alert_json(a: &Alert) -> Value {
    serde_json::json!({
        "col": a.col, "op": a.op.as_str(), "value": a.value,
        "severity": a.severity, "message": a.message,
    })
}

fn parse_alert(v: &Value) -> Option<Alert> {
    Some(Alert {
        col: v.get("col")?.as_str()?.to_string(),
        op: Op::parse(v.get("op").and_then(Value::as_str).unwrap_or("eq"))?,
        value: json_value_str(v.get("value")),
        // `mid` — a severity `valid_severity` actually accepts. This defaulted
        // to "warn", which the validator rejected, so the fallback could only
        // ever return `None`: an alert written without a severity was dropped
        // by the very line meant to give it one.
        severity: valid_severity(v.get("severity").and_then(Value::as_str).unwrap_or("mid"))?
            .to_string(),
        message: v
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

fn json_value_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// Alert severities, escalating: `low` < `mid` < `high` < `critical`.
///
/// THE spelling rule, including the aliases. Anything that has to understand a
/// severity — the rule parser here, the tone map in `widget` — normalises
/// through this rather than listing the words again.
///
/// `warn` is an alias for `mid` because the console teaches that word two lines
/// away: a HIGHLIGHT takes a TONE, whose vocabulary is `warn`/`danger`, so an
/// operator writing an ALERT reaches for `warn` and used to have the whole rule
/// silently refused. The vocabularies stay distinct; the obvious crossing is
/// accepted rather than punished.
pub(crate) fn valid_severity(s: &str) -> Option<&'static str> {
    match s.to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "mid" | "medium" | "warn" | "warning" => Some("mid"),
        "high" => Some("high"),
        "critical" | "crit" => Some("critical"),
        _ => None,
    }
}

/// The severities, quietest first — the ONE ordering, so "the loudest of these"
/// means the same thing wherever it is asked.
const SEVERITIES: [&str; 4] = ["low", "mid", "high", "critical"];

/// How loud a severity is. An unrecognised one ranks lowest rather than
/// panicking; `valid_severity` is what refuses those at the door.
fn severity_rank(s: &str) -> usize {
    SEVERITIES.iter().position(|x| *x == s).unwrap_or(0)
}

/// Parse a compact filter expression: `col op value` (e.g. `state = RUNNING`).
fn parse_filter_expr(s: &str) -> Option<Filter> {
    let t: Vec<&str> = s.split_whitespace().collect();
    if t.len() < 3 {
        return None;
    }
    Some(Filter {
        col: t[0].to_string(),
        op: Op::parse(t[1])?,
        value: t[2..].join(" "),
    })
}

/// Parse a compact highlight expression: `col op value tone [row|cell]`
/// (e.g. `pnl < 0 danger row`). `tone` must be a real tone.
fn parse_highlight_expr(s: &str) -> Option<Rule> {
    let t: Vec<&str> = s.split_whitespace().collect();
    if t.len() < 4 {
        return None;
    }
    let tone = parse_tone(t[3])?;
    Some(Rule {
        col: t[0].to_string(),
        op: Op::parse(t[1])?,
        value: t[2].to_string(),
        tone,
        whole_row: t.get(4).is_some_and(|x| x.eq_ignore_ascii_case("row")),
    })
}

/// Parse a compact alert expression: `col op value severity [message…]`
/// (e.g. `price > 100 warn breakout`).
fn parse_alert_expr(s: &str) -> Option<Alert> {
    let t: Vec<&str> = s.split_whitespace().collect();
    if t.len() < 4 {
        return None;
    }
    Some(Alert {
        col: t[0].to_string(),
        op: Op::parse(t[1])?,
        value: t[2].to_string(),
        severity: valid_severity(t[3])?.to_string(),
        message: t.get(4..).map(|m| m.join(" ")).unwrap_or_default(),
    })
}

/// Read one persisted rule array: the rules that parse, and — into `unparsed`,
/// verbatim — the elements that do not.
///
/// The two halves are read in ONE place so a new rule kind cannot get the
/// keeping-what-it-cannot-read half wrong by omission.
fn read_rules<T>(
    config: &std::collections::BTreeMap<String, Value>,
    key: &'static str,
    parse: fn(&Value) -> Option<T>,
    unparsed: &mut std::collections::BTreeMap<&'static str, Vec<Value>>,
) -> Vec<T> {
    let Some(arr) = config.get(key).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut good = Vec::new();
    for v in arr {
        match parse(v) {
            Some(rule) => good.push(rule),
            None => unparsed.entry(key).or_default().push(v.clone()),
        }
    }
    good
}

/// `id [event [label…]]` — the ACTIONS prompt.
///
/// Positional like the other rule grammars, and the tail is the label because
/// a label is the only part that wants spaces in it. `id` alone is a whole
/// action: both the event and the label default to it.
fn parse_action_expr(s: &str) -> Option<super::action::Action> {
    let mut it = s.split_whitespace();
    let id = it.next()?.to_string();
    let event = it.next().map(str::to_string);
    let rest: Vec<&str> = it.collect();
    let label = (!rest.is_empty()).then(|| rest.join(" "));
    Some(super::action::Action { id, label, event })
}

/// A rule-entry prompt shown in edit mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleKind {
    Filter,
    Highlight,
    Alert,
    Action,
}

/// What marks a mode label as a rule PROMPT rather than a plain mode.
///
/// Load-bearing, not decoration. The config editor is derived from the focused
/// widget's mode label, and `chrome_means_editing` keeps it open across a
/// prompt by recognising this suffix — so a rule kind whose label lacked it
/// would make the editor vanish the moment that prompt opened, and the operator
/// would type a rule blind. That is the bug `chrome_means_editing` exists to
/// prevent, and it would come back silently.
///
/// Named here and asserted by a test over every [`RuleKind`], so a kind added
/// later cannot forget it.
const PROMPT_SUFFIX: char = '?';

impl RuleKind {
    /// Every kind, so a test can hold the invariants over all of them — a list
    /// that is written down is one a new variant has to be added to.
    #[cfg(test)]
    const ALL: [RuleKind; 4] = [
        RuleKind::Filter,
        RuleKind::Highlight,
        RuleKind::Alert,
        RuleKind::Action,
    ];

    fn label(self) -> &'static str {
        match self {
            RuleKind::Filter => "filter?",
            RuleKind::Highlight => "highlight?",
            RuleKind::Alert => "alert?",
            RuleKind::Action => "action?",
        }
    }

    /// The grammar, shown when what was typed does not parse. An operator who
    /// typed the wrong shape needs the right shape, not a rejection.
    fn grammar(self) -> &'static str {
        match self {
            RuleKind::Filter => "col op value  (e.g. state = RUNNING)",
            RuleKind::Highlight => "col op value tone [row|cell]  (e.g. pnl lt 0 danger row)",
            RuleKind::Alert => "col op value severity [message]  (e.g. price gt 100 high breakout)",
            // An action names no column, so it is the one rule kind with
            // nothing to validate against the grid — see `commit_rule`.
            RuleKind::Action => "id [event [label…]]  (e.g. open row.open Open in browser)",
        }
    }
}

/// An open rule-entry prompt: what is being written, what has been typed, and
/// why the last attempt to commit it was refused.
///
/// The buffer SURVIVES a refusal. A rule the grid would not take used to close
/// the prompt and vanish, so a single mistyped column meant retyping the whole
/// expression — and, since nothing said why, retyping it the same way.
#[derive(Debug, Clone)]
struct Prompt {
    kind: RuleKind,
    buf: String,
    error: Option<String>,
}

impl Prompt {
    fn new(kind: RuleKind) -> Prompt {
        Prompt {
            kind,
            buf: String::new(),
            error: None,
        }
    }
}

/// An open rule prompt, as the editor draws it: the label, what has been typed,
/// and the refusal to show under it.
pub struct PromptView<'a> {
    pub label: &'static str,
    pub buf: &'a str,
    pub error: Option<&'a str>,
    /// The shape this rule kind takes, shown while the line is still empty.
    pub grammar: &'static str,
}

/// One navigable item in the edit-mode list.
#[derive(Clone, Copy)]
enum EditItem {
    Col(usize),
    Filter(usize),
    Highlight(usize),
    Alert(usize),
    Action(usize),
}

/// Which list the edit cursor is in, and how far down it — the public,
/// columns-free view of `edit_cursor`.
///
/// The editor draws the FILTERS and ALERTS lists but does not know the grid's
/// column set, so it cannot re-derive the flat index `edit_cursor` walks. It
/// asks for this instead. Without it the cursor moved (`j`/`k`) and `d` deleted
/// the row it was on, with nothing on screen saying which row that was — you
/// were deleting a rule you could not see selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditSection {
    /// A column, toggled in the grid's own body rather than in the editor.
    Column,
    Filter,
    Highlight,
    Alert,
    /// A row action — what `Enter` offers on the grid's selection.
    Action,
}

/// The keys that act INSIDE a focused widget — the vi half of the hybrid.
///
/// Listed here because they are handled here: these are not keymap bindings, so
/// nothing else in the console can enumerate them. The help page used to show
/// only the keymap, which meant it described how to move BETWEEN panes and said
/// nothing whatever about how to use one — the half an operator needs first.
///
/// A [`KeyTable`], so the class test in `layout::tiling`
/// (`every_published_key_is_one_its_handler_consumes`) can press every entry
/// against [`Grid::handle_key`] and require a [`GridEvent`] other than
/// `Ignored`. It published `i` for "configure this widget" while the handler
/// had bound `e` — see the `e` arm for why `e` and not `i` — so the one page
/// that tells an operator how to use a pane named a key that did nothing. The
/// old test for this page compared its text to the help page's text, which both
/// halves of a lie satisfy equally well.
pub fn help_keys() -> KeyTable {
    &[
        ("j k / ↑ ↓", "move the cursor"),
        ("h l / ← →", "move the column cursor"),
        // BOTH spellings, because the handler answers both. It deliberately
        // takes `PgUp`/`PgDn` as well as the vim chords — "a table that only
        // answered to the first would be unusable to anyone who has not learned
        // vim" — and then this page named only the vim ones, so the operator
        // the second spelling exists for was the one not told it existed.
        ("^d ^u / PgUp PgDn", "half a page"),
        ("g G / Home End", "first row / last row"),
        ("/", "search the rows"),
        ("v", "visual mode — select rows"),
        ("y", "yank the selection"),
        ("Enter", "submit the selection"),
        ("e", "configure this widget"),
        ("Esc", "clear the mark"),
    ]
}

/// Most alerts one poll may raise.
///
/// This is a bound on WORK, not on taste. Each fired alert becomes a
/// `Request::Alert`, and the runtime answers each one with a POST to the
/// notifier that it BLOCKS on, on the event-loop thread. `poll_alerts` produces
/// one per (rule × matching row), which is a property of the data rather than of
/// the configuration: a source returning twenty thousand rows against a rule
/// that matches them all raised twenty thousand notifications, each a blocking
/// round trip, and the console stopped redrawing until every one had finished or
/// timed out. One rule and one careless query was enough.
///
/// Twenty is chosen to be past any plausible number an operator would read and
/// far short of a number that stalls a frame. Whatever is held back is
/// SUMMARISED rather than dropped quietly — a cap nobody is told about reads as
/// "nothing else matched".
const MAX_ALERTS_PER_POLL: usize = 20;

/// An alert that just started matching — handed to the host to route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiredAlert {
    pub severity: String,
    pub message: String,
    /// The row that triggered it (its stable key).
    pub row: String,
}

/// The grid's persistent interaction + config state.
///
/// `Clone` so the renderer can take a working copy: `render` needs the drawn
/// AREA to size its vertical window, and the renderer is the only thing that
/// knows the rect. Cloning is the honest way to give it that without handing
/// `&mut` to a draw path — a Grid is a handful of rules and strings, and there
/// are as many of them as there are panes.
#[derive(Clone)]
pub struct Grid {
    mode: Mode,
    /// Cursor row, an index into the *filtered* rows — where the cursor is,
    /// once [`sel`](Self::sel) has said which row that is.
    cursor: usize,
    /// The IDENTITY of the row the cursor is on. The index is a position in a
    /// list that the next refresh may reorder; the key is the row.
    ///
    /// A streaming source prepends, so a positional cursor crawled away from
    /// the row the operator had chosen — visibly, at the rate rows arrived —
    /// and a visual selection yanked with `y` handed the host rows that had
    /// never been highlighted. Resolved against the live rows before every
    /// move, re-remembered after; `None`, or a key no longer present, falls
    /// back to the clamped index, which is the right answer when the row the
    /// operator was on has genuinely gone.
    sel: Option<String>,
    /// Cursor column, an index into the *visible* columns.
    ///
    /// STORED raw and READ through [`Grid::cur_col`], which clamps it to the
    /// column set it is being read against. It is only re-clamped in `clamp`,
    /// and the edit-mode branches return before reaching it — so between hiding
    /// a column and the next ordinary key this number can point past the end.
    col: usize,
    /// Which of the two cursors is currently DRAWN — see [`Highlight`].
    highlight: Highlight,
    /// Search query; empty when inactive. `searching` = currently typing it.
    query: String,
    searching: bool,
    /// Visual-mode selection anchor (the other end is the cursor), as an index
    /// and — for the same reason as [`sel`](Self::sel) — as an identity.
    anchor: Option<usize>,
    anchor_key: Option<String>,
    /// Edit-mode cursor over the flat list of editable items.
    edit_cursor: usize,
    /// How many columns `edit_items` last put at the front of its flat list.
    /// Recorded where the grid IS handed the columns, so `edit_selection` can
    /// answer without them.
    last_ncols: usize,
    /// First visible row. Kept rather than recomputed from the cursor, which is
    /// what lets the cursor travel to the bottom of the pane before the rows
    /// start moving. Held in step by `clamp`, which runs after every key.
    top: usize,
    /// Whether row 0 means "follow the newest" rather than "hold this row".
    ///
    /// OFF by default, and opt-in per widget, because the two behaviours are
    /// right for different sources. A PREPENDING source pushes the cursor down
    /// one place per tick, so a cursor parked at the live edge drifts into
    /// history without the operator touching anything — there, position is what
    /// they mean. Everywhere else identity is: a records table that repolls
    /// must not let a new arrival at index 0 slide a different record under a
    /// cursor the operator is about to press `e` on.
    ///
    /// Set unconditionally, this shipped the second bug: the edit form opened
    /// on the wrong record and a save wrote to it.
    tail_at_top: bool,
    /// An active rule-entry prompt (edit mode).
    prompt: Option<Prompt>,
    /// Alert `rule|row` keys currently matching — an alert fires once per
    /// crossing (re-arms when the row stops matching).
    fired: BTreeSet<String>,
    /// Notices about this grid's own config (an unreadable rule, a widget that
    /// cannot run its rules), awaiting drain by the host.
    notices: Vec<FiredAlert>,
    /// Notice messages already delivered to the host.
    ///
    /// `from_config` regenerates the notices from scratch, and the app rebuilds
    /// the widget on EVERY config change — so one unreadable rule re-raised its
    /// notice on every keystroke in the config editor, and each one is a
    /// blocking notifier round trip. The same reason `fired` is carried across
    /// a rebuild, applied to the same problem.
    said: BTreeSet<String>,
    area_w: u16,
    area_h: u16,
    /// Config (persisted in the widget's config): hidden columns, filters,
    /// highlight rules, and alert rules.
    hidden: BTreeSet<String>,
    /// Action ids switched OFF for this pane.
    ///
    /// A pane's action list is merged from three places — `actions.toml`, this
    /// widget's own config, and (when they exist) whatever a running service
    /// registers. An operator could add to that and override by id, but not take
    /// one away: the only way to stop offering a default was to stop shipping
    /// it, which is the wrong pane's problem.
    ///
    /// A set of DISABLED ids rather than a list of enabled ones, exactly like
    /// `hidden`: an action added to `actions.toml` later should appear on every
    /// pane that has not said otherwise, and an enabled-list would silently
    /// exclude it from all of them.
    actions_off: BTreeSet<String>,
    filters: Vec<Filter>,
    highlights: Vec<Rule>,
    alerts: Vec<Alert>,
    /// This pane's own row actions — see [`super::action`]. Persisted.
    actions: Vec<super::action::Action>,
    /// What the NODE behind this grid says can be done to a row, from its
    /// manifest — with `params`, which is what turns an offer into a form.
    ///
    /// The grid owns these for the same reason it owns the filters: it is the
    /// view over the table, and "what can be done to the row under the cursor"
    /// is a property of that view. They were derived at the menu's call site
    /// instead, which meant the ACTIONS tab could not see them and an operator
    /// could not switch one off.
    node_actions: Vec<crate::node::schema::ActionSpec>,
    /// Which node declared them, so an offer can say where it came from.
    node: Option<String>,
    /// The file's defaults, pushed in by the host every frame and NEVER
    /// persisted: they belong to `actions.toml`, not to this pane. Kept
    /// separate from `actions` for exactly that reason — merging them into the
    /// pane's own would write the whole default set into every widget's config
    /// the first time anything else on the grid was edited.
    default_actions: Vec<super::action::Action>,
    /// Explicit column order/inclusion; empty = infer from the data.
    columns_cfg: Vec<String>,
    /// Persisted rules this grid could NOT read, kept verbatim under their
    /// config key so they are written back out untouched.
    ///
    /// Dropping them was a quiet data-loss path with two steps: load
    /// `filter_map`-ed the bad element away, and then the next unrelated edit —
    /// toggling a column — re-emitted the whole array through `config_json` and
    /// overwrote `tree.json` without it. One mistyped operator in one rule and
    /// the console garbage-collected an operator's own rule off disk.
    unparsed: std::collections::BTreeMap<&'static str, Vec<Value>>,
}

impl Grid {
    /// Build from a widget's config (`hidden`, `highlights`, `columns`).
    pub fn from_config(config: &std::collections::BTreeMap<String, Value>) -> Grid {
        let hidden = config
            .get("hidden")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let actions_off = config
            .get("actions_off")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let columns_cfg = config
            .get("columns")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        // Each rule array is read into the rules that parse plus the elements
        // that did not, VERBATIM — see `unparsed`. A rule the console cannot
        // read is the operator's text, not the console's to delete.
        let mut unparsed: std::collections::BTreeMap<&'static str, Vec<Value>> =
            std::collections::BTreeMap::new();
        let highlights = read_rules(config, "highlights", parse_rule, &mut unparsed);
        let filters = read_rules(config, "filters", parse_filter, &mut unparsed);
        let alerts = read_rules(config, "alerts", parse_alert, &mut unparsed);
        // This pane's own row actions — merged with the file's defaults by the
        // app at menu time, not here, so editing `actions.toml` reaches panes
        // that are already open.
        let actions = read_rules(
            config,
            "actions",
            super::action::Action::parse,
            &mut unparsed,
        );
        // One notice per unreadable rule, drained by the host like any other:
        // an inactive rule the operator believes is armed is exactly the state
        // an alert exists to prevent.
        let notices: Vec<FiredAlert> = unparsed
            .iter()
            .flat_map(|(key, bad)| {
                bad.iter().map(move |v| FiredAlert {
                    severity: "mid".into(),
                    message: format!("unreadable {key} rule kept but INACTIVE: {v}"),
                    row: String::new(),
                })
            })
            .collect();
        Grid {
            actions,
            actions_off,
            node_actions: Vec::new(),
            node: None,
            default_actions: Vec::new(),
            mode: Mode::Normal,
            cursor: 0,
            sel: None,
            col: 0,
            // A grid opens with its first row marked: the cursor has to be
            // somewhere, and a table you can act on with no visible selection
            // is the bug this whole axis exists to prevent.
            highlight: Highlight::Row,
            query: String::new(),
            searching: false,
            anchor: None,
            anchor_key: None,
            edit_cursor: 0,
            top: 0,
            last_ncols: 0,
            tail_at_top: false,
            prompt: None,
            fired: BTreeSet::new(),
            said: BTreeSet::new(),
            notices,
            area_w: 0,
            area_h: 0,
            hidden,
            filters,
            highlights,
            alerts,
            columns_cfg,
            unparsed,
        }
    }

    /// Whether a chrome label means the grid is being CONFIGURED — edit mode
    /// itself, or one of its rule prompts.
    ///
    /// A prompt reports its own label (`filter?`) rather than `edit`, because
    /// the title has to say what is being typed. Consumers that ask "is this
    /// widget being edited" must not compare against `"edit"` alone: the config
    /// editor did, so opening a rule prompt made it vanish and the operator
    /// typed the rule blind, with the buffer rendered nowhere.
    ///
    /// Colocated with [`mode_str`](Self::mode_str), which produces these
    /// labels, so a new prompt kind cannot be added to one without the other.
    pub fn chrome_means_editing(label: Option<&str>) -> bool {
        matches!(label, Some(l) if l == "edit" || l.ends_with(PROMPT_SUFFIX))
    }

    pub fn mode_str(&self) -> &'static str {
        if let Some(p) = &self.prompt {
            p.kind.label()
        } else if self.searching {
            "search"
        } else {
            self.mode.as_str()
        }
    }

    /// The mode chrome for the widget title — `None` in plain normal mode (no
    /// clutter), `Some` for visual/edit/search.
    pub fn mode_chrome(&self) -> Option<&'static str> {
        match self.mode_str() {
            "normal" => None,
            other => Some(other),
        }
    }

    /// The open rule prompt, for the editor to draw.
    ///
    /// The buffer had no renderer at all: `mode_str` put `filter?` in the pane
    /// title and the characters went nowhere, so a rule was typed BLIND and a
    /// refusal was indistinguishable from a rule that worked.
    pub fn prompt(&self) -> Option<PromptView<'_>> {
        self.prompt.as_ref().map(|p| PromptView {
            label: p.kind.label(),
            buf: &p.buf,
            error: p.error.as_deref(),
            grammar: p.kind.grammar(),
        })
    }

    /// Is the grid capturing free text (search or a rule prompt)? While it is,
    /// the host must feed it raw keys — the app's `:`/`g`/digit leaders must not
    /// steal characters meant for the buffer.
    pub fn is_capturing(&self) -> bool {
        self.searching || self.prompt.is_some()
    }

    /// Whether the GRID owns the next key, so a host widget must not act on it.
    ///
    /// Broader than [`is_capturing`](Self::is_capturing): it also covers edit
    /// and visual mode, where the grid's own bindings (`d` deletes a RULE, `y`
    /// yanks a selection) collide with a host's CRUD keys. A widget that asked
    /// only "is it capturing text" still stole `d` in edit mode and turned
    /// "delete this filter" into "delete this record from the server".
    ///
    /// One predicate, so every host asks the same question.
    pub fn owns_keys(&self) -> bool {
        self.is_capturing() || self.mode != Mode::Normal
    }

    /// Where the cursor is in `vis`: the row it is ON if that row is still
    /// there, else the stored index clamped into range.
    ///
    /// Pure, so `render` (which must not mutate) resolves identically to the
    /// key handlers — the bar is drawn on the row a key would act on.
    fn cursor_in(&self, vis: &[&GridRow]) -> usize {
        if let Some(key) = &self.sel {
            if let Some(i) = vis.iter().position(|r| &r.key == key) {
                return i;
            }
        }
        self.cursor.min(vis.len().saturating_sub(1))
    }

    /// The visual anchor's position in `vis`, resolved the same way.
    fn anchor_in(&self, vis: &[&GridRow]) -> Option<usize> {
        if let Some(key) = &self.anchor_key {
            if let Some(i) = vis.iter().position(|r| &r.key == key) {
                return Some(i);
            }
        }
        self.anchor.map(|a| a.min(vis.len().saturating_sub(1)))
    }

    /// Bring the stored index back onto the row the operator can see, BEFORE a
    /// move is applied to it — otherwise `j` moves one row down from wherever
    /// the row has drifted to, not from where the bar is.
    fn resolve_cursor(&mut self, columns: &[Column], rows: &[GridRow]) {
        let vis = self.filtered(columns, rows);
        self.cursor = self.cursor_in(&vis);
        if self.anchor.is_some() {
            self.anchor = self.anchor_in(&vis);
        }
    }

    /// Record which row the cursor now points AT, after a move — the identity
    /// the next refresh will resolve against.
    fn remember_cursor(&mut self, columns: &[Column], rows: &[GridRow]) {
        let vis = self.filtered(columns, rows);
        // At the top of a STREAMING list the cursor tracks the POSITION.
        //
        // Holding the row by identity is right everywhere else — the record an
        // operator selected must not slide out from under them. But a streaming
        // source prepends: every new row pushes the remembered one down, so a
        // cursor parked at the live edge drifts into history a row per tick.
        // Walk it back to the top and the drift starts again; keep pressing `j`
        // and you end up at the oldest row, where the viewport pins and the
        // table looks like it stopped streaming. It has not — the operator has
        // been carried away from where the data arrives.
        //
        // So row 0 means "follow the newest", the way a log viewer does.
        self.sel = if self.cursor == 0 && self.tail_at_top {
            None
        } else {
            vis.get(self.cursor).map(|r| r.key.clone())
        };
        // The anchor is remembered on the SAME terms as the cursor, and
        // forgotten with the selection it belongs to — a stale key would
        // resurrect a range the operator has already cancelled.
        //
        // "Same terms" is load-bearing: index 0 tracks the position, so an
        // anchor there must too. Held by identity while the cursor was
        // positional, the two ends of a selection resolved differently and a
        // prepending stream grew the range one row per tick — the operator
        // pressed `v` on one row and `y` handed the host every row that had
        // arrived since.
        self.anchor_key = match self.anchor {
            Some(0) if self.tail_at_top => None,
            Some(a) => vis.get(a).map(|r| r.key.clone()),
            None => None,
        };
    }

    /// Scroll the cursor by a few rows (mouse wheel). Returns whether it moved.
    /// Move the row cursor by `by`, clamped to the rows currently VISIBLE.
    ///
    /// Clamped against the filtered set, not the raw one: with a filter up, the
    /// last row is the last row an operator can see, and a cursor past it is a
    /// selection on something not on screen.
    ///
    /// Public because the console drives this from its keymap. `handle_key` is
    /// the grid's own `match` and the console deliberately does NOT use it —
    /// the widget's keys are trie bindings now, so that they can be rebound,
    /// counted and listed. This is the verb behind `row-down`.
    pub fn move_cursor(&mut self, by: isize, columns: &[Column], rows: &[GridRow]) {
        let n = self.filtered(columns, rows).len();
        if n == 0 {
            return;
        }
        self.before_move(columns, rows);
        let at = self.cursor.min(n - 1);
        self.cursor = crate::clamped((at as isize).saturating_add(by), 0, n as isize - 1) as usize;
        // The axis you MOVE is the axis that shows.
        self.highlight = Highlight::Row;
        self.after_move(columns, rows);
    }

    /// Put the cursor on the first or last VISIBLE row.
    pub fn cursor_to_end(&mut self, last: bool, columns: &[Column], rows: &[GridRow]) {
        let n = self.filtered(columns, rows).len();
        self.before_move(columns, rows);
        self.cursor = if last { n.saturating_sub(1) } else { 0 };
        self.highlight = Highlight::Row;
        self.after_move(columns, rows);
    }

    /// Where the cursor is, clamped to what is visible.
    pub fn cursor_at(&self, columns: &[Column], rows: &[GridRow]) -> usize {
        let n = self.filtered(columns, rows).len();
        self.cursor.min(n.saturating_sub(1))
    }

    /// The first row of the vertical window — ONE definition, so the row a host
    /// anchors on and the row this grid draws cannot disagree.
    fn window_top(&self, cursor: usize, n: usize) -> usize {
        crate::console::paint::ui::window_start(self.top, cursor, self.body_h(), n)
    }

    /// How far DOWN THE DRAWN BODY the cursor row is — what a host needs to
    /// hang something off it.
    ///
    /// Not [`Grid::cursor_at`], which is the cursor's index in the whole
    /// filtered list. The two agree only while the pane has not scrolled, and
    /// the row-action menu was anchored on the index: 30 rows into a 12-row
    /// pane it was placed 30 lines below the header, off the pane entirely, so
    /// the menu owned the keyboard with nothing on screen to dismiss.
    pub fn cursor_screen_row(&self, columns: &[Column], rows: &[GridRow]) -> usize {
        let vis = self.filtered(columns, rows);
        let cursor = self.cursor_in(&vis);
        cursor.saturating_sub(self.window_top(cursor, vis.len()))
    }

    /// Move the COLUMN cursor, and mark the column it lands on.
    ///
    /// Marking is part of moving. `Highlight::Col` is what draws the cursor
    /// down the grid, and a column cursor that moved without it would be a
    /// selection an operator cannot see — which matters most for `dd`, where
    /// what is about to be deleted has to be visible before the key is pressed.
    ///
    /// Public because the console drives this from its keymap; `handle_key` is
    /// the grid's own `match` and the console deliberately does not use it, so
    /// that these keys can be rebound, counted and listed.
    pub fn move_col(&mut self, by: isize, columns: &[Column], rows: &[GridRow]) {
        let n = self.visible_columns(columns).len();
        if n == 0 {
            return;
        }
        self.before_move(columns, rows);
        let at = self.cur_col(n);
        self.col = crate::clamped((at as isize).saturating_add(by), 0, n as isize - 1) as usize;
        // In VISUAL mode the row range is the whole point, so a sideways step
        // scrolls the columns without taking the mark off it.
        if self.mode == Mode::Normal {
            self.highlight = Highlight::Col;
        }
        self.after_move(columns, rows);
    }

    /// Put the COLUMN cursor at `i` — after an edit that moved the columns
    /// around under it.
    ///
    /// A delete, a paste or an undo rearranges the column set, and the mark has
    /// to end up on the column the operator can see the result on: after `dd`
    /// the one that slid into the gap, after `p` the one that just moved. The
    /// host knows which index that is, because it is the host that did the
    /// rearranging.
    pub fn set_col(&mut self, i: usize) {
        self.col = i;
        self.highlight = Highlight::Col;
    }

    /// Which column the cursor is on, by KEY, or `None` if there are none.
    ///
    /// The key rather than the index, because every caller outside this type
    /// wants to name a column in a config: an index into the visible set means
    /// something different the moment a column is hidden.
    pub fn selected_column(&self, columns: &[Column]) -> Option<String> {
        let vis = self.visible_columns(columns);
        vis.get(self.cur_col(vis.len())).map(|c| c.key.clone())
    }

    /// Enter or leave VISUAL mode — a range of rows, anchored where it started.
    ///
    /// Leaving drops the anchor and the mark together: an anchor left behind
    /// would make the next `v` select from wherever the cursor was two
    /// selections ago.
    pub fn toggle_visual(&mut self, columns: &[Column], rows: &[GridRow]) {
        self.before_move(columns, rows);
        if self.mode == Mode::Visual {
            self.mode = Mode::Normal;
            self.anchor = None;
        } else {
            self.mode = Mode::Visual;
            self.anchor = Some(self.cursor);
            // A visual range is a range of ROWS, so entering it marks the row
            // whatever was marked before.
            self.highlight = Highlight::Row;
        }
        self.after_move(columns, rows);
    }

    /// Is a visual range open?
    pub fn is_visual(&self) -> bool {
        self.mode == Mode::Visual
    }

    /// HALF A SCREENFUL — what `Ctrl-d`/`Ctrl-u` move by, in the widget that
    /// knows how many rows its pane draws. The console asks for this rather
    /// than keeping a constant of its own: a page that did not match the
    /// screenful in front of the operator is not a page.
    pub fn page(&self) -> usize {
        (self.body_h() / 2).max(1)
    }

    /// Which axis is marked — so a host refusing a row action can say WHY.
    pub fn marked(&self) -> Highlight {
        self.highlight
    }

    pub fn scroll(&mut self, up: bool, columns: &[Column], rows: &[GridRow]) -> bool {
        let n = self.filtered(columns, rows).len();
        if n == 0 {
            return false;
        }
        self.before_move(columns, rows);
        const STEP: usize = 3;
        let new = if up {
            self.cursor.saturating_sub(STEP)
        } else {
            (self.cursor + STEP).min(n - 1)
        };
        if new != self.cursor {
            self.cursor = new;
            // Moving the row cursor marks the row, whatever moved it — a wheel
            // notch is the same motion as `j`, and one of them leaving the mark
            // on the column would be a distinction the operator cannot see a
            // reason for.
            self.highlight = Highlight::Row;
            self.after_move(columns, rows);
            true
        } else {
            false
        }
    }

    /// Set the row search query directly — the `:search` command's entry point,
    /// as opposed to the interactive `/` prompt. An empty query clears it.
    pub fn set_query(&mut self, q: &str) {
        self.query = q.to_string();
        self.searching = false;
        self.cursor = 0;
        // A new query is a new list: the row that was under the cursor is not
        // the row that should be under it now.
        self.sel = None;
        // And neither is the row the VISUAL anchor named. The interactive `/`
        // prompt is guarded to Normal mode, but `:search` is reachable in Visual
        // — a grid does not capture keys there, so `:` falls through to the
        // command line. Leaving the anchor behind pointed the selection at rows
        // the operator never highlighted: `resolve_cursor` clamps a stale anchor
        // into the new list, so `y` handed the host three search results instead
        // of the four rows that were marked.
        self.anchor = None;
        self.anchor_key = None;
    }

    /// The current search query, for reporting what a command did.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Move the cursor to the data row under a content-relative click `dy`.
    /// Returns whether the cursor moved. No-op in edit mode (whose rows are the
    /// config editor, not data) or on the header.
    pub fn click_row(&mut self, dy: u16, columns: &[Column], rows: &[GridRow]) -> bool {
        if self.mode == Mode::Edit {
            return false;
        }
        let vis = self.filtered(columns, rows);
        if vis.is_empty() {
            return false;
        }
        // Rendered layout: header, data rows from `top`, then the search line
        // at the bottom.
        let hdr = self.header_rows();
        let dy = dy as usize;
        if dy < hdr {
            return false;
        }
        let body_h = self.body_h();
        // Below the last DRAWN data row there is no row to select — the search
        // prompt lives there now, and a click on a prompt you are typing into
        // must do nothing. Without this the click mapped past the window and
        // scrolled the pane to a row that was not on screen.
        let offset = dy - hdr;
        if offset >= body_h {
            return false;
        }
        let cursor = self.cursor_in(&vis);
        let top = self.window_top(cursor, vis.len());
        let target = (top + offset).min(vis.len() - 1);
        // Clicking a row MARKS it, even when the cursor was already there: the
        // operator pointed at a row and the grid has to say it heard them —
        // and a click after `Esc` must give back a selection to act on.
        let moved = target != cursor;
        self.cursor = target;
        self.highlight = Highlight::Row;
        drop(vis);
        self.remember_cursor(columns, rows);
        moved
    }

    /// The key of the row the cursor is on, given the current data — the stable
    /// selection identity a host can act on (e.g. the records widget's CRUD).
    ///
    /// `None` when the row is not MARKED. A host acts on the selection, and
    /// "the selection" has to mean the thing the operator can see selected —
    /// otherwise `Esc` would hide the bar and leave `d` still armed on the row
    /// that used to be under it.
    pub fn selected_key(&self, columns: &[Column], rows: &[GridRow]) -> Option<String> {
        if self.highlight != Highlight::Row {
            return None;
        }
        let visible = self.filtered(columns, rows);
        let i = self.cursor_in(&visible);
        visible.get(i).map(|r| r.key.clone())
    }

    /// Make row 0 follow the newest row — for a source that PREPENDS.
    pub fn follow_stream(&mut self) {
        self.tail_at_top = true;
    }

    pub fn set_area(&mut self, w: u16, h: u16) {
        self.area_w = w;
        self.area_h = h;
    }

    /// This pane's own row actions, before the file's defaults are merged in.
    pub fn actions(&self) -> &[super::action::Action] {
        &self.actions
    }

    /// Hand the grid the file's default actions.
    ///
    /// Pushed every frame by the host rather than read once when the widget is
    /// built, so editing `actions.toml` reaches panes that are already open.
    pub fn set_default_actions(&mut self, defaults: &[super::action::Action]) {
        if self.default_actions != defaults {
            self.default_actions = defaults.to_vec();
        }
    }

    /// Everything `Enter` will offer here: this pane's, then the defaults it
    /// did not name.
    /// Tell the grid what its node declares.
    pub fn set_node_actions(&mut self, node: &str, specs: Vec<crate::node::schema::ActionSpec>) {
        self.node = Some(node.to_string());
        self.node_actions = specs;
    }

    /// **Everything on offer for the row under the cursor.**
    ///
    /// The node's own verbs first — they are the ones specific to what the
    /// operator is looking at — then the console-wide ones, merged by id with
    /// the node's winning. Anything switched off in the ACTIONS tab is left
    /// out, which is the point of the grid owning this: an offer the operator
    /// has turned off should not be on the menu, and while these were derived
    /// at the call site the tab could not see them to turn them off at all.
    pub fn row_offers(&self) -> Vec<super::action::Offer> {
        let mut out = super::action::offers(
            self.node.as_deref(),
            &self.node_actions,
            &super::action::merge(&self.actions, &self.default_actions),
        );
        out.retain(|o| !self.actions_off.contains(&o.id));
        out
    }

    pub fn menu_actions(&self) -> Vec<super::action::Action> {
        let mut all = super::action::merge(&self.actions, &self.default_actions);
        all.retain(|a| !self.actions_off.contains(&a.id));
        all
    }

    /// Every action this pane KNOWS about, and whether it is switched on.
    ///
    /// What the ACTIONS tab lists — the merged set, not just this widget's own
    /// `actions` key, which was all the editor could see. An operator cannot
    /// turn off what the editor will not show them.
    pub fn all_actions(&self) -> Vec<(super::action::Action, bool)> {
        super::action::merge(&self.actions, &self.default_actions)
            .into_iter()
            .map(|a| {
                let on = !self.actions_off.contains(&a.id);
                (a, on)
            })
            .collect()
    }

    /// Switch the action at `i` in [`all_actions`](Self::all_actions) on or off.
    fn toggle_action(&mut self, i: usize) -> bool {
        let Some((a, _)) = self.all_actions().into_iter().nth(i) else {
            return false;
        };
        if !self.actions_off.remove(&a.id) {
            self.actions_off.insert(a.id);
        }
        true
    }

    /// Whether the live search line is drawn at all.
    ///
    /// The condition was written out three times — here, in `body_h`, and in
    /// `render` — each deriving its own answer to the same question. `render` is
    /// the one that actually decides (it pushes the line), so a drift in either
    /// of the others would have mapped clicks to the wrong row or let the window
    /// paint past the bottom of the tile. One question now.
    fn showing_search(&self) -> bool {
        self.searching || !self.query.is_empty()
    }

    /// Rows of chrome the pane spends: the header, plus the search line when it
    /// is shown.
    fn chrome_rows(&self) -> usize {
        self.header_rows() + usize::from(self.showing_search())
    }

    /// Rows drawn ABOVE the data — just the header.
    ///
    /// Split from [`chrome_rows`](Self::chrome_rows), which counts every row
    /// chrome consumes, because the search line moved to the BOTTOM. One number
    /// used to answer both questions; with the line below the data, "how many
    /// rows does chrome cost" and "how far down do the data rows start" stopped
    /// being the same number, and a click would have landed one row off while
    /// a search was open.
    fn header_rows(&self) -> usize {
        1
    }

    /// Lines available for data rows: the area minus the chrome (so the window
    /// never paints past the tile and clips the cursor row). At least one row
    /// always renders.
    fn body_h(&self) -> usize {
        (self.area_h as usize)
            .saturating_sub(self.chrome_rows())
            .max(1)
    }

    /// All columns in effective display order: the configured order first (for
    /// keys that exist), then any remaining columns in data order — so a partial
    /// `columns` config never drops a column.
    fn ordered_columns<'a>(&self, columns: &'a [Column]) -> Vec<&'a Column> {
        let mut out: Vec<&Column> = Vec::new();
        for k in &self.columns_cfg {
            if let Some(c) = columns.iter().find(|c| &c.key == k) {
                if !out.iter().any(|x| x.key == c.key) {
                    out.push(c);
                }
            }
        }
        for c in columns {
            if !out.iter().any(|x| x.key == c.key) {
                out.push(c);
            }
        }
        out
    }

    /// WHICH COLUMN THE CURSOR IS ON, as an index into a set of `ncols` visible
    /// columns — the single answer every reader of the column cursor uses.
    ///
    /// `self.col` is raw and can outrun the visible set: hiding a column in the
    /// editor returns through `config_changed`, and leaving edit mode returns
    /// too, so neither reaches `clamp`. Only the NEXT ordinary key repairs the
    /// index.
    ///
    /// While the readers each clamped for themselves — or did not — they
    /// disagreed for exactly that window, and the two that mattered were the
    /// header mark and `Enter`. `render` drew the mark on the last column;
    /// `Enter` read `self.col` raw, `cols.get` returned `None`, the match arm
    /// fell through, and the grid returned `Ignored`: no action menu, and the
    /// key went on to the host widget as if the operator had never marked a
    /// column. Nothing on screen said why, and pressing it a second time worked.
    ///
    /// So it is a function, not a second clamp: the mark and the action cannot
    /// disagree if they cannot answer separately.
    fn cur_col(&self, ncols: usize) -> usize {
        self.col.min(ncols.saturating_sub(1))
    }

    /// The visible columns: the effective order, minus hidden ones.
    fn visible_columns<'a>(&self, columns: &'a [Column]) -> Vec<&'a Column> {
        self.ordered_columns(columns)
            .into_iter()
            .filter(|c| !self.hidden.contains(&c.key))
            .collect()
    }

    /// Move the column at effective-order index `i` one step (`later` = right).
    /// Materializes the order into `columns_cfg` and swaps. Returns success.
    fn reorder_column(&mut self, i: usize, later: bool, columns: &[Column]) -> bool {
        let mut order: Vec<String> = self
            .ordered_columns(columns)
            .iter()
            .map(|c| c.key.clone())
            .collect();
        let j = if later { i + 1 } else { i.wrapping_sub(1) };
        if i >= order.len() || j >= order.len() {
            return false;
        }
        order.swap(i, j);
        self.columns_cfg = order;
        true
    }

    /// Rows passing the active filters (AND) and search, in display order.
    fn filtered<'a>(&self, columns: &[Column], rows: &'a [GridRow]) -> Vec<&'a GridRow> {
        // Resolve each filter to a column index ONCE, not once per row. This ran
        // a linear scan of the columns for every filter of every row — the work
        // was O(rows × filters × columns) on a path that runs on every frame AND
        // every keystroke, all of it re-deriving the same handful of indices.
        let cols: Vec<(Option<usize>, &Filter)> = self
            .filters
            .iter()
            .map(|f| (columns.iter().position(|c| c.key == f.col), f))
            .collect();
        rows.iter()
            .filter(|r| {
                let passes_filters = cols.iter().all(|(idx, f)| match idx {
                    // Unknown column → skip that filter (don't blank the grid).
                    None => true,
                    Some(i) => r
                        .cells
                        .get(*i)
                        .is_some_and(|cell| f.op.test(cell, &f.value)),
                });
                let passes_search = self.query.is_empty()
                    || r.cells
                        .iter()
                        .any(|c| contains_ignore_case(&c.text, &self.query));
                passes_filters && passes_search
            })
            .collect()
    }

    /// Handle a key in the current mode.
    pub fn handle_key(&mut self, chord: Chord, columns: &[Column], rows: &[GridRow]) -> GridEvent {
        self.before_move(columns, rows);
        let ev = self.handle_key_inner(chord, columns, rows);
        self.after_move(columns, rows);
        ev
    }

    /// THE BOOKKEEPING EVERY CURSOR VERB OWES, WHICHEVER DOOR IT CAME IN BY.
    ///
    /// `handle_key` is not the only way these cursors move. The console drives
    /// [`Grid::move_cursor`], [`Grid::cursor_to_end`], [`Grid::move_col`] and
    /// [`Grid::toggle_visual`] straight from its keymap — deliberately, so the
    /// keys can be rebound, counted and listed — and while this pair lived
    /// inside `handle_key` those four skipped it entirely: `sel` was never
    /// written, so a point landing between two keystrokes moved the selection
    /// out from under the operator, and `top` never advanced, so the window was
    /// re-derived from the cursor on every frame and the bar sat pinned to the
    /// bottom line. Both are the failures `sel` and `top` exist to prevent.
    ///
    /// A verb that moves a cursor goes BETWEEN these two calls. Nothing else in
    /// this file may write `cursor`, `col` or `top` directly.
    fn before_move(&mut self, columns: &[Column], rows: &[GridRow]) {
        // Record the column count HERE — the one point every key passes through
        // while holding the columns. It used to be taken in `clamp`, which the
        // edit-mode branch returns before reaching, so it stayed 0: the editor
        // marked the first FILTER while the cursor was still on a column, and
        // `d` then deleted nothing while pointing at a row.
        self.last_ncols = columns.len();
        // The cursor is an identity that a refresh may have moved: put the
        // index back on that row before the verb acts on it.
        self.resolve_cursor(columns, rows);
    }

    /// The other half of [`Grid::before_move`]: record the row landed on, and
    /// bring the window along with it.
    fn after_move(&mut self, columns: &[Column], rows: &[GridRow]) {
        self.remember_cursor(columns, rows);
        self.clamp(columns, rows);
    }

    fn handle_key_inner(
        &mut self,
        chord: Chord,
        columns: &[Column],
        rows: &[GridRow],
    ) -> GridEvent {
        // ALT BELONGS TO THE WINDOW LAYER, WHOLE.
        //
        // Every arm below matches on `chord.code` alone, so each of them also
        // answered the Alt-modified spelling of its key: `Alt-j` is focus-down,
        // `Alt-v` opens a rows container and `Alt-e` toggles a split, and a
        // focused grid would have taken all three and moved its own cursor
        // instead. The mod key is the operator's choice of window leader — a
        // widget that eats it takes the console's navigation away from them.
        //
        // Refused HERE rather than per-arm because per-arm is what let this
        // happen: a motion added later would have to remember, and the one
        // added last did not.
        if chord.alt {
            return GridEvent::Ignored;
        }
        // Edit mode: manage columns / filters / highlights / alerts.
        if self.mode == Mode::Edit {
            // A rule-entry prompt is active: build it, commit on Enter.
            if self.prompt.is_some() {
                match chord.code {
                    KeyCode::Esc => self.prompt = None,
                    KeyCode::Enter => {
                        let p = self.prompt.take().expect("prompt is some");
                        let typed = p.buf.trim().to_string();
                        match self.commit_rule(p.kind, &typed, columns) {
                            Ok(()) => return self.config_changed(),
                            // Refused: keep the prompt open with what was typed
                            // and why it was refused, so the fix is an edit
                            // rather than retyping the whole rule blind.
                            Err(why) => {
                                self.prompt = Some(Prompt {
                                    kind: p.kind,
                                    buf: p.buf,
                                    error: Some(why),
                                });
                            }
                        }
                    }
                    // The shared line editor — the same `Ctrl-W`/`Ctrl-U` the
                    // `:` line and the palette answer to. A rule is the longest
                    // thing typed anywhere in the console, so the prompt that
                    // could least afford to be retyped was the one with no way
                    // to cut a word.
                    _ => {
                        if let Some(p) = &mut self.prompt {
                            if super::super::paint::ui::edit_end(&mut p.buf, chord) {
                                p.error = None;
                            }
                        }
                    }
                }
                return GridEvent::Consumed;
            }
            let items = self.edit_items(columns);
            let ec = self.edit_cursor.min(items.len().saturating_sub(1));
            match chord.code {
                KeyCode::Esc | KeyCode::Enter => self.mode = Mode::Normal,
                // `v` leaves edit straight into visual (no Esc-to-normal first).
                KeyCode::Char('v') => {
                    self.mode = Mode::Visual;
                    self.anchor = Some(self.cursor);
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    self.edit_cursor = (ec + 1).min(items.len().saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => self.edit_cursor = ec.saturating_sub(1),
                // On the ACTIONS list, space switches one on or off for this
                // pane — the same gesture that hides a column, because it is the
                // same question asked of a different list.
                KeyCode::Char(' ') => {
                    if let Some(EditItem::Action(i)) = items.get(ec) {
                        let i = *i;
                        if self.toggle_action(i) {
                            return self.config_changed();
                        }
                    }
                    if let Some(EditItem::Col(i)) = items.get(ec) {
                        let key = self.ordered_columns(columns).get(*i).map(|c| c.key.clone());
                        if let Some(key) = key {
                            if !self.hidden.remove(&key) {
                                self.hidden.insert(key);
                            }
                            return self.config_changed();
                        }
                    }
                }
                // Reorder the column under the cursor: `[` earlier, `]` later.
                KeyCode::Char('[') | KeyCode::Char(']') => {
                    if let Some(EditItem::Col(i)) = items.get(ec).copied() {
                        let later = chord.code == KeyCode::Char(']');
                        if self.reorder_column(i, later, columns) {
                            self.edit_cursor = if later { i + 1 } else { i.saturating_sub(1) };
                            return self.config_changed();
                        }
                    }
                }
                KeyCode::Char('d') => {
                    if self.delete_edit_item(items.get(ec)) {
                        return self.config_changed();
                    }
                }
                KeyCode::Char('f') => self.prompt = Some(Prompt::new(RuleKind::Filter)),
                KeyCode::Char('h') => self.prompt = Some(Prompt::new(RuleKind::Highlight)),
                KeyCode::Char('a') => self.prompt = Some(Prompt::new(RuleKind::Alert)),
                // `c` for a`c`tion — `a` is the alert's, the same clash the
                // ACTIONS tab's mnemonic has and resolved the same way.
                KeyCode::Char('c') => self.prompt = Some(Prompt::new(RuleKind::Action)),
                _ => {}
            }
            return GridEvent::Consumed;
        }
        // While typing a search, keys build the query.
        if self.searching {
            match chord.code {
                KeyCode::Esc => {
                    self.query.clear();
                    self.searching = false;
                }
                KeyCode::Enter => self.searching = false,
                _ => {
                    super::super::paint::ui::edit_end(&mut self.query, chord);
                }
            }
            self.clamp(columns, rows);
            return GridEvent::Consumed;
        }
        // CTRL IS A CHORD, NOT A LETTER — and only `^d`/`^u` are this widget's.
        //
        // The same per-arm matching that gave Alt away gave Ctrl away: `Ctrl-e`
        // opened the pane's configuration, `Ctrl-v` entered visual mode. Below
        // edit mode and below the search box on purpose — both of those run the
        // shared line editor, where `Ctrl-W` and `Ctrl-U` are how a word and a
        // line are cut, and refusing Ctrl there would break every prompt.
        if chord.ctrl && !matches!(chord.code, KeyCode::Char('d') | KeyCode::Char('u')) {
            return GridEvent::Ignored;
        }
        let page = self.page();
        // NORMAL-mode Enter opens the action menu — but only when there is
        // something to offer. With no actions configured it falls through to
        // the widget, which is where `Enter` already means something on some
        // panes (a record editor opens on it), and taking that over by default
        // would be a behaviour change nobody asked for.
        if self.mode == Mode::Normal && chord.code == KeyCode::Enter {
            let any = !self.menu_actions().is_empty();
            match self.highlight {
                Highlight::Row if any => {
                    if let Some(key) = self.selected_key(columns, rows) {
                        return GridEvent::Act {
                            keys: vec![key],
                            column: None,
                        };
                    }
                }
                // A marked COLUMN acts on the column, not on a row — the
                // operator marked the column for a reason.
                Highlight::Col if any => {
                    let cols = self.visible_columns(columns);
                    // `cur_col`, not `self.col` — the column the operator can
                    // SEE marked is the one this acts on. See `cur_col`.
                    if let Some(c) = cols.get(self.cur_col(cols.len())) {
                        return GridEvent::Act {
                            keys: Vec::new(),
                            column: Some(c.key.clone()),
                        };
                    }
                }
                _ => {}
            }
        }
        // Visual-mode-only keys: enter/leave and submit.
        match (self.mode, chord.code) {
            (Mode::Normal, KeyCode::Char('v')) => {
                self.toggle_visual(columns, rows);
                return GridEvent::Consumed;
            }
            // `e` enters edit — from Normal OR directly from Visual (no need
            // to Esc to Normal first). Leaving Visual clears the selection.
            //
            // `e` for EDIT, chosen by the operator over the `i` this used to
            // be. `i` is vim's insert and reads as "type into this row", which
            // is not what happens: the pane opens its CONFIGURATION.
            //
            // The cost is real and was the reason `i` replaced `e` once
            // already: many terminals deliver `Alt+e` as ESC followed by `e`,
            // and `Alt-e` is the window layer's toggle-split — so on those
            // terminals a split can arrive as "escape, then edit" and open this
            // editor instead. That is a terminal splitting a chord, not the
            // console misreading one, and Esc closes what it opens. Decided
            // with the trade-off on the table.
            (Mode::Normal, KeyCode::Char('e')) | (Mode::Visual, KeyCode::Char('e')) => {
                self.mode = Mode::Edit;
                self.edit_cursor = 0;
                self.prompt = None;
                self.anchor = None;
                return GridEvent::Consumed;
            }
            (Mode::Visual, KeyCode::Esc) | (Mode::Visual, KeyCode::Char('v')) => {
                self.toggle_visual(columns, rows);
                return GridEvent::Consumed;
            }
            (Mode::Visual, KeyCode::Enter) | (Mode::Visual, KeyCode::Char('y')) => {
                let keys = self.selected_keys(columns, rows);
                let menu = chord.code == KeyCode::Enter && !self.menu_actions().is_empty();
                self.mode = Mode::Normal;
                self.anchor = None;
                // `y` always yanks; `Enter` asks WHICH action when there are
                // any. Splitting them keeps the yank an operator already has
                // rather than replacing it with a menu they now have to
                // dismiss.
                return if menu {
                    GridEvent::Act { keys, column: None }
                } else {
                    GridEvent::Submit(keys)
                };
            }
            _ => {}
        }
        // Esc marks nothing. The cursors keep their positions — this is about
        // what is DRAWN — but `selected_key` reports no selection while it is
        // clear, so a host's row actions have nothing to act on. Clearing the
        // mark while leaving `d` armed on an invisible row is the failure this
        // is written the other way round to avoid.
        if chord.code == KeyCode::Esc && self.mode == Mode::Normal {
            // Only when there IS something to clear, so an Esc into an already
            // clear grid falls through to the tile layer (closing an overlay,
            // say) rather than being silently eaten.
            if self.highlight != Highlight::None {
                self.highlight = Highlight::None;
                return GridEvent::Consumed;
            }
            return GridEvent::Ignored;
        }
        // EVERY MOTION GOES THROUGH THE PUBLIC VERB, not through `self.cursor`.
        //
        // The console drives those same verbs from its keymap, so a motion
        // written here instead would be a second implementation of it — and the
        // two drifted: the keys marked the axis they moved and remembered the
        // row they landed on, and the console's path did neither. The verb owns
        // both, so a motion added later cannot forget them.
        //
        // The column steps MOVE from `cur_col`, not from the raw field, which
        // is what `move_col` does. `self.col` is kept unclamped on purpose (see
        // its doc) and is only meaningful once measured against the column set
        // being read. Stepping from the raw value meant that after a column was
        // hidden — leaving `self.col` past the end — the first press recomputed
        // a value that clamped straight back to where the cursor already was,
        // so the first left-arrow moved nothing and the operator pressed it
        // twice.
        let consumed = match chord.code {
            KeyCode::Char('j') | KeyCode::Down if !chord.ctrl => {
                self.move_cursor(1, columns, rows);
                true
            }
            KeyCode::Char('k') | KeyCode::Up if !chord.ctrl => {
                self.move_cursor(-1, columns, rows);
                true
            }
            // A page at a time. `Ctrl-d`/`Ctrl-u` are the vim spelling and
            // `PageDown`/`PageUp` the one every other program uses — a table
            // that only answered to the first would be unusable to anyone who
            // has not learned vim, in a widget whose whole job is scrolling.
            KeyCode::Char('d') if chord.ctrl => {
                self.move_cursor(page as isize, columns, rows);
                true
            }
            KeyCode::PageDown => {
                self.move_cursor(page as isize, columns, rows);
                true
            }
            KeyCode::Char('u') if chord.ctrl => {
                self.move_cursor(-(page as isize), columns, rows);
                true
            }
            KeyCode::PageUp => {
                self.move_cursor(-(page as isize), columns, rows);
                true
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.cursor_to_end(false, columns, rows);
                true
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.cursor_to_end(true, columns, rows);
                true
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.move_col(1, columns, rows);
                true
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.move_col(-1, columns, rows);
                true
            }
            // Search only makes sense in normal mode.
            KeyCode::Char('/') if self.mode == Mode::Normal => {
                self.searching = true;
                self.query.clear();
                true
            }
            _ => false,
        };
        self.clamp(columns, rows);
        if consumed {
            GridEvent::Consumed
        } else {
            GridEvent::Ignored
        }
    }

    /// The inclusive `[lo, hi]` row range currently selected in visual mode.
    ///
    /// Both ends are resolved by IDENTITY against the rows in hand, so a
    /// refresh between `v` and `y` cannot hand the host a range of rows the
    /// operator never highlighted.
    fn selection_range(&self, vis: &[&GridRow]) -> Option<(usize, usize)> {
        if self.mode != Mode::Visual || vis.is_empty() {
            return None;
        }
        let anchor = self.anchor_in(vis)?;
        let cur = self.cursor_in(vis);
        Some((anchor.min(cur), anchor.max(cur)))
    }

    /// The keys of the rows selected in visual mode (empty if not visual).
    fn selected_keys(&self, columns: &[Column], rows: &[GridRow]) -> Vec<String> {
        let vis = self.filtered(columns, rows);
        match self.selection_range(&vis) {
            Some((lo, hi)) => vis[lo..=hi].iter().map(|r| r.key.clone()).collect(),
            None => Vec::new(),
        }
    }

    /// Evaluate alert rules against ALL rows; return the alerts that NEWLY match
    /// this poll. An alert fires once per crossing — it re-arms only after the
    /// row stops matching — so a persistent condition is not re-fired every tick.
    pub fn poll_alerts(&mut self, columns: &[Column], rows: &[GridRow]) -> Vec<FiredAlert> {
        let mut current = BTreeSet::new();
        let mut newly = Vec::new();
        for a in &self.alerts {
            let Some(i) = columns.iter().position(|c| c.key == a.col) else {
                continue;
            };
            for r in rows {
                let Some(cell) = r.cells.get(i) else { continue };
                if a.op.test(cell, &a.value) {
                    // Include severity+message so two distinct rules sharing a
                    // col/op/value on the same row each fire (else the second is
                    // permanently suppressed by the first's crossing).
                    let key = format!(
                        "{}|{}|{}|{}|{}|{}",
                        a.col,
                        a.op.as_str(),
                        a.value,
                        a.severity,
                        a.message,
                        r.key
                    );
                    if !self.fired.contains(&key) {
                        let message = if a.message.is_empty() {
                            format!("{} {} {}", a.col, a.op.as_str(), a.value)
                        } else {
                            a.message.clone()
                        };
                        newly.push(FiredAlert {
                            severity: a.severity.clone(),
                            message,
                            row: r.key.clone(),
                        });
                    }
                    current.insert(key);
                }
            }
        }
        self.fired = current;
        // Bounded, because every one of these becomes a BLOCKING round trip on
        // the event-loop thread — see [`MAX_ALERTS_PER_POLL`].
        if newly.len() > MAX_ALERTS_PER_POLL {
            let dropped = newly.split_off(MAX_ALERTS_PER_POLL);
            // Never a SILENT cap. The operator is told how many were held back,
            // at the LOUDEST severity among them, so a single critical cannot be
            // lost inside a flood of low ones.
            let worst = dropped
                .iter()
                .map(|a| severity_rank(&a.severity))
                .max()
                .unwrap_or(0);
            newly.push(FiredAlert {
                severity: SEVERITIES[worst].to_string(),
                message: format!(
                    "{} more rows matched an alert rule this poll — not sent",
                    dropped.len()
                ),
                // No row: the summary is about the rule set, not about any one
                // record.
                row: String::new(),
            });
        }
        newly
    }

    /// Take over the INTERACTION state of the grid this one replaces.
    ///
    /// A widget is rebuilt whenever its config changes, because some widgets
    /// cache config at construction (`SourceWidget` holds its source name), and
    /// one that kept reading the old config after the operator changed it was a
    /// real bug. But a rebuilt widget arrives with a fresh `Grid` — Normal mode,
    /// cursor at the top, nothing fired — so the rebuild silently threw away
    /// everything the operator was doing.
    ///
    /// The two requirements only look opposed. The config half of a grid SHOULD
    /// come from the new config; the interaction half should survive, because
    /// the operator did not stop interacting. So the rebuild carries it over and
    /// neither has to give way.
    ///
    /// This is why no call site has to remember anything. Suppressing the
    /// rebuild instead — which is what `mark_configured` does — has to be
    /// remembered at every place that writes a config, and four of the five
    /// places forgot: stepping the refresh interval, choosing a source, and
    /// committing a MODE or a DESCRIPTION each dropped the editor the operator
    /// was typing into, on the keystroke that made the edit.
    ///
    /// `fired` comes across too. It is the alert dedup set, and a grid that
    /// forgot it re-raised every already-matching alert the moment any config
    /// changed — each one a blocking notifier round trip.
    pub fn adopt_interaction(&mut self, prev: &Grid) {
        self.mode = prev.mode;
        self.cursor = prev.cursor;
        self.sel = prev.sel.clone();
        self.col = prev.col;
        self.highlight = prev.highlight;
        self.query = prev.query.clone();
        self.searching = prev.searching;
        self.anchor = prev.anchor;
        self.anchor_key = prev.anchor_key.clone();
        self.edit_cursor = prev.edit_cursor;
        self.last_ncols = prev.last_ncols;
        self.top = prev.top;
        self.prompt = prev.prompt.clone();
        self.fired = prev.fired.clone();
        self.said = prev.said.clone();
        // A notice the previous grid already delivered is not news. The list
        // itself is rebuilt from the new config — it is which of them have been
        // SAID that carries over.
        self.notices.retain(|n| !self.said.contains(&n.message));
        self.area_w = prev.area_w;
        self.area_h = prev.area_h;
        // NOT carried, on purpose: `hidden`, `filters`, `highlights`, `alerts`,
        // `columns_cfg` and `unparsed` are the CONFIG half — taking those from
        // the old grid is exactly the "kept reading the old config" bug. Nor
        // `notices`, which belong to the new config's own parse, nor
        // `tail_at_top`, which the widget's constructor sets from what it is.
    }

    /// Drain the config notices this grid has raised since the last call.
    pub fn take_notices(&mut self) -> Vec<FiredAlert> {
        let out = std::mem::take(&mut self.notices);
        self.said.extend(out.iter().map(|n| n.message.clone()));
        out
    }

    /// Emit a `ConfigChanged` event carrying the grid's current config.
    fn config_changed(&self) -> GridEvent {
        GridEvent::ConfigChanged(self.config_json())
    }

    /// The grid's editable config as JSON, to merge into the widget's persisted
    /// config (preserving other keys like `type`).
    pub(crate) fn config_json(&self) -> Value {
        use EditSection as S;
        serde_json::json!({
            "hidden": self.hidden.iter().cloned().collect::<Vec<String>>(),
            "actions_off": self.actions_off.iter().cloned().collect::<Vec<String>>(),
            "columns": self.columns_cfg,
            "filters": self.rule_values(S::Filter),
            "highlights": self.rule_values(S::Highlight),
            "alerts": self.rule_values(S::Alert),
            "actions": self.rule_values(S::Action),
        })
    }

    /// **The rules on one editable section, IN EDIT ORDER** — what this build
    /// understands, then what it kept verbatim.
    ///
    /// The order [`Self::config_json`] writes, and therefore the order every
    /// row index in the editor means. An editor that read the STORED array
    /// instead drew one list and deleted from another: an unreadable rule
    /// sitting first in the file shifted every parsed rule down by one in the
    /// list [`Self::delete_at`] addresses, so `d` on the broken rule removed
    /// the working rule under it and left the broken one on screen.
    ///
    /// Anything drawing these rules goes through here rather than reading the
    /// config, so what is drawn, what the cursor counts and what `d` deletes
    /// are one list by construction.
    pub fn rule_values(&self, section: EditSection) -> Vec<Value> {
        match section {
            EditSection::Filter => {
                self.with_unparsed("filters", self.filters.iter().map(filter_json))
            }
            EditSection::Highlight => {
                self.with_unparsed("highlights", self.highlights.iter().map(rule_json))
            }
            EditSection::Alert => self.with_unparsed("alerts", self.alerts.iter().map(alert_json)),
            EditSection::Action => self.with_unparsed(
                "actions",
                self.actions.iter().map(super::action::Action::to_value),
            ),
            EditSection::Column => Vec::new(),
        }
    }

    /// How many rules this build could READ on a section — the boundary
    /// between the parsed rules and the ones kept verbatim.
    fn parsed_len(&self, section: EditSection) -> usize {
        match section {
            EditSection::Filter => self.filters.len(),
            EditSection::Highlight => self.highlights.len(),
            EditSection::Alert => self.alerts.len(),
            EditSection::Action => self.actions.len(),
            EditSection::Column => 0,
        }
    }

    /// One rule array as it goes back to disk: what the grid understands, then
    /// what it kept without understanding. Writing only the first half is how
    /// an unreadable rule got garbage-collected by an unrelated edit.
    fn with_unparsed(&self, key: &'static str, good: impl Iterator<Item = Value>) -> Vec<Value> {
        let mut out: Vec<Value> = good.collect();
        if let Some(bad) = self.unparsed.get(key) {
            out.extend(bad.iter().cloned());
        }
        out
    }

    /// Where the edit cursor is, as a list and an index — or `None` when the
    /// grid is not in edit mode.
    ///
    /// Pure arithmetic over the same layout `edit_items` builds
    /// (columns → filters → highlights → alerts → actions), so the two cannot
    /// disagree about which row is selected.
    ///
    /// That sentence was false for the ACTIONS section, and said so confidently
    /// enough that nobody checked: this counted `self.actions.len()` — the
    /// pane's OWN actions — while `edit_items` builds a row per MERGED action,
    /// own plus the defaults from `actions.toml`. Any default at all, which is
    /// the normal case, and the two disagreed: `j` walked to a row `edit_items`
    /// had, `Space` toggled the right action, and the config editor drew its
    /// marker on a different section entirely — an alert, or the wrong column.
    /// `EditSection` exists precisely because "deleting a rule you cannot see
    /// selected" already happened once.
    pub fn edit_selection(&self) -> Option<(EditSection, usize)> {
        if self.mode != Mode::Edit {
            return None;
        }
        let (nc, nf, nh) = (self.last_ncols, self.filters.len(), self.highlights.len());
        let na = self.alerts.len();
        // The MERGED count, exactly as `edit_items` builds it.
        let total = nc + nf + nh + na + self.all_actions().len();
        if total == 0 {
            return None;
        }
        let i = self.edit_cursor.min(total - 1);
        Some(if i < nc {
            (EditSection::Column, i)
        } else if i < nc + nf {
            (EditSection::Filter, i - nc)
        } else if i < nc + nf + nh {
            (EditSection::Highlight, i - nc - nf)
        } else if i < nc + nf + nh + na {
            (EditSection::Alert, i - nc - nf - nh)
        } else {
            (EditSection::Action, i - nc - nf - nh - na)
        })
    }

    /// The flat, ordered list of edit-mode items (columns, then each rule kind).
    fn edit_items(&self, columns: &[Column]) -> Vec<EditItem> {
        let mut v: Vec<EditItem> = (0..columns.len()).map(EditItem::Col).collect();
        v.extend((0..self.filters.len()).map(EditItem::Filter));
        v.extend((0..self.highlights.len()).map(EditItem::Highlight));
        v.extend((0..self.alerts.len()).map(EditItem::Alert));
        // The MERGED list, so the cursor reaches a default the operator wants to
        // switch off — not only the ones this widget declared.
        v.extend((0..self.all_actions().len()).map(EditItem::Action));
        v
    }

    /// Parse a typed rule expression, check it against the LIVE columns, and add
    /// it. `Err` carries what to tell the operator.
    ///
    /// Validation happens here, once, for all three rule kinds — because a rule
    /// naming a column that does not exist fails DIFFERENTLY in each of them and
    /// silently in all three: a filter matches every row, an alert never fires,
    /// a highlight tones nothing. One typo, three unrelated-looking symptoms,
    /// no message. Rules are checked where they are WRITTEN, where the operator
    /// is still looking at what they typed.
    fn commit_rule(&mut self, kind: RuleKind, s: &str, columns: &[Column]) -> Result<(), String> {
        let known = |col: &str| columns.iter().any(|c| c.key == col);
        let unknown = |col: &str| {
            let names: Vec<&str> = columns.iter().map(|c| c.key.as_str()).take(6).collect();
            format!("no column `{col}` — this grid has: {}", names.join(", "))
        };
        match kind {
            // An action names no COLUMN, so there is nothing to check it
            // against — the validation the other three share exists because a
            // rule naming a missing column fails silently, and an action cannot
            // make that mistake. What it can do is name nothing at all.
            RuleKind::Action => match parse_action_expr(s) {
                Some(a) => {
                    // Same id twice would make the menu offer two entries the
                    // operator cannot tell apart, and the merge with the
                    // defaults ambiguous about which one it beat.
                    if self.actions.iter().any(|x| x.id == a.id) {
                        return Err(format!("this grid already has an action `{}`", a.id));
                    }
                    self.actions.push(a);
                    Ok(())
                }
                None => Err(kind.grammar().to_string()),
            },
            RuleKind::Filter => match parse_filter_expr(s) {
                Some(f) if !known(&f.col) => Err(unknown(&f.col)),
                Some(f) => {
                    self.filters.push(f);
                    Ok(())
                }
                None => Err(kind.grammar().to_string()),
            },
            RuleKind::Highlight => match parse_highlight_expr(s) {
                Some(r) if !known(&r.col) => Err(unknown(&r.col)),
                Some(r) => {
                    self.highlights.push(r);
                    Ok(())
                }
                None => Err(kind.grammar().to_string()),
            },
            RuleKind::Alert => match parse_alert_expr(s) {
                Some(a) if !known(&a.col) => Err(unknown(&a.col)),
                Some(a) => {
                    self.alerts.push(a);
                    Ok(())
                }
                None => Err(kind.grammar().to_string()),
            },
        }
    }

    /// Switch the row at `(section, i)` on or off.
    ///
    /// Addressed the way the CONFIG MODAL addresses a row — by the list it is
    /// in and its index within that list — rather than by the flat `edit_cursor`
    /// the in-widget editor walks. The two editors show the same lists through
    /// different windows, so they share the operation and differ only in how
    /// they name the row.
    ///
    /// Only ACTIONS toggle from the modal. A column is toggled in the grid's own
    /// body, where the operator can see the column they are hiding, and a rule
    /// is either configured or deleted — there is no "off" for one to be in.
    pub(crate) fn toggle_at(&mut self, section: EditSection, i: usize) -> bool {
        match section {
            EditSection::Action => self.toggle_action(i),
            EditSection::Column
            | EditSection::Filter
            | EditSection::Highlight
            | EditSection::Alert => false,
        }
    }

    /// Delete the row at `(section, i)` — the section-addressed half of
    /// [`Self::toggle_at`], over the same core the in-widget editor's `d` uses.
    ///
    /// A DEFAULT action cannot be deleted here and correctly does nothing:
    /// `delete_edit_item` guards on this pane's OWN actions, and the merged list
    /// puts those first, so an index past them is a default that belongs to
    /// `actions.toml`. Switching it off is what the operator wants and
    /// [`Self::toggle_at`] is where they get it.
    pub(crate) fn delete_at(&mut self, section: EditSection, i: usize) -> bool {
        // A RULE KEPT VERBATIM IS STILL DELETABLE. It is addressed past the
        // parsed ones (see `rule_values`), and if `d` could not reach it, a
        // rule this build cannot read could never be taken off the pane it is
        // on — the operator would press `d` on the row they can see and watch
        // a different rule disappear.
        //
        // ACTIONS are not in this branch: their row index runs over the MERGED
        // list (this pane's own, then `actions.toml`'s), so an index past the
        // parsed ones is a default, and `delete_edit_item` already refuses it.
        if matches!(
            section,
            EditSection::Filter | EditSection::Highlight | EditSection::Alert
        ) {
            let n = self.parsed_len(section);
            if i >= n {
                let key = match section {
                    EditSection::Filter => "filters",
                    EditSection::Highlight => "highlights",
                    _ => "alerts",
                };
                let j = i - n;
                return match self.unparsed.get_mut(key) {
                    Some(v) if j < v.len() => {
                        v.remove(j);
                        true
                    }
                    _ => false,
                };
            }
        }
        let item = match section {
            EditSection::Filter => EditItem::Filter(i),
            EditSection::Highlight => EditItem::Highlight(i),
            EditSection::Alert => EditItem::Alert(i),
            EditSection::Action => EditItem::Action(i),
            EditSection::Column => return false,
        };
        self.delete_edit_item(Some(&item))
    }

    /// Delete the rule at an edit item (columns are not deletable). Returns
    /// whether anything was removed.
    fn delete_edit_item(&mut self, item: Option<&EditItem>) -> bool {
        match item {
            Some(EditItem::Filter(i)) if *i < self.filters.len() => {
                self.filters.remove(*i);
                true
            }
            Some(EditItem::Highlight(i)) if *i < self.highlights.len() => {
                self.highlights.remove(*i);
                true
            }
            Some(EditItem::Alert(i)) if *i < self.alerts.len() => {
                self.alerts.remove(*i);
                true
            }
            Some(EditItem::Action(i)) if *i < self.actions.len() => {
                self.actions.remove(*i);
                true
            }
            _ => false,
        }
    }

    fn clamp(&mut self, columns: &[Column], rows: &[GridRow]) {
        let n = self.filtered(columns, rows).len();
        self.cursor = self.cursor.min(n.saturating_sub(1));
        let vcols = self.visible_columns(columns).len();
        self.col = self.col.min(vcols.saturating_sub(1));
        // Follow the cursor if it has just left the window — and no further, so
        // a filter that shortened the list cannot leave the view past its end.
        self.top = self.window_top(self.cursor, n);
        self.last_ncols = columns.len();
    }

    /// Render the grid to semantic rows: a header, then the visible row window,
    /// with the cursor row toned `Focus` and highlight rules applied elsewhere.
    /// The pane keeps showing its DATA in every mode, including edit — the
    /// grid never replaces its own content with an editor. It used to, with a
    /// sectioned editor drawn here in place of the rows, which hid exactly the
    /// data being configured; the fix was to put the editor in a floating modal
    /// over the layout instead. That modal (`config.rs`) is deleted along
    /// with the rest of the data layer and its generated replacement is
    /// designed, not built (`docs/planning/console-plugins.md` §5) — but the
    /// constraint it was built to satisfy belongs to the grid, so it is
    /// recorded here rather than travelling with the editor.
    pub fn render(&self, columns: &[Column], rows: &[GridRow]) -> Vec<Row> {
        let vcols = self.visible_columns(columns);
        if vcols.is_empty() {
            return vec![row_of(vec![Cell::text("no columns").toned(Tone::Muted)])];
        }
        let vis = self.filtered(columns, rows);
        // By identity, so the bar stays on the operator's row while a streaming
        // source shuffles the list under it.
        let cursor = self.cursor_in(&vis);

        // Horizontal window: columns fit into the width, keeping the cursor col
        // visible. Column i's source index is looked up from the host row.
        let widths = self.col_widths(columns, &vcols, &vis);
        let col_window = self.window_cols(&widths);

        // Vertical window: rows minus the header (and search line), cursor kept
        // visible. `body_h` reserves the search line so the window doesn't
        // overflow the tile and clip the bottom (cursor) row.
        let body_h = self.body_h();
        let top = crate::console::paint::ui::window_start(self.top, cursor, body_h, vis.len());

        let mut out = Vec::with_capacity(body_h + 2);
        // The CURRENT COLUMN is marked in the header.
        //
        // `h`/`l` have always moved a column cursor, but it was only ever read
        // to decide the horizontal scroll window — nothing drew it. So the keys
        // worked and the operator had no way to tell: pressing `l` on a table
        // whose columns all fit changed nothing visible at all, which reads as
        // "columns cannot be selected".
        let cur_col = self.cur_col(vcols.len());
        // Marked only when the COLUMN is the marked axis. Lit while the row was
        // marked, the header pointed at a column the operator was not on and
        // put a second answer to "what am I on" beside the row bar.
        let col_marked = self.highlight == Highlight::Col;
        out.push(row_of(
            col_window
                .clone()
                // Headers render uppercase (the column key stays lower-case).
                .map(|ci| {
                    let head = Cell::text(vcols[ci].title.to_uppercase());
                    if col_marked && ci == cur_col {
                        // Full-strength against muted neighbours. NOT `Focus`
                        // (that is the row cursor's bar — a header wearing it
                        // reads as a row, putting two cursors on screen) and
                        // NOT `Selected` (that is the visual-mode range). The
                        // column cursor is a third thing and needs a third
                        // signal, not a borrowed one.
                        head
                    } else {
                        head.toned(Tone::Muted)
                    }
                })
                .collect(),
        ));

        let selection = self.selection_range(&vis);
        let row_marked = self.highlight == Highlight::Row;
        for (ri, r) in vis.iter().enumerate().skip(top).take(body_h) {
            let is_cursor = row_marked && ri == cursor;
            let is_selected = !is_cursor && selection.is_some_and(|(lo, hi)| ri >= lo && ri <= hi);
            let cells = col_window
                .clone()
                .map(|ci| {
                    let src = self.source_index(columns, vcols[ci]);
                    let gcell = src.and_then(|s| r.cells.get(s));
                    let text = gcell.map(|c| c.text.clone()).unwrap_or_default();
                    let host_tone = gcell.map(|c| c.tone).unwrap_or(Tone::Text);
                    let mut cell = Cell {
                        text,
                        align: vcols[ci].align,
                        tone: host_tone,
                    };
                    // Precedence: the marked axis > visual selection > config
                    // highlight > the host's own semantic tone.
                    //
                    // The marked COLUMN wears the same tone as the marked ROW.
                    // They are the same statement — "this is where the cursor
                    // is" — and only ever one of them is on screen, since the
                    // axis you move is the axis that shows. Toned as the
                    // visual-range band instead, the column read as a weaker
                    // kind of selection than the row, which is a distinction
                    // with nothing behind it.
                    //
                    // The column is banded DOWN the grid, not just lit in its
                    // header: `←`/`→` on a table whose columns all fit changed
                    // one header cell's brightness and nothing else, which
                    // reads as "columns cannot be selected".
                    if is_cursor || (col_marked && ci == cur_col) {
                        cell.tone = Tone::Focus;
                    } else if is_selected {
                        // The visual RANGE stays its own, quieter band: it is a
                        // set of rows the operator has gathered, not the one
                        // row the cursor is on, and the two are on screen
                        // together.
                        cell.tone = Tone::Selected;
                    } else if let Some(t) = self.highlight_for(vcols[ci], r, columns) {
                        cell.tone = t;
                    }
                    cell
                })
                .collect();
            // The row carries its IDENTITY out with it. `widget::Row::key` is
            // documented as a stable identity "so selection holds under
            // refresh", and the grid — the one place that HAS the identity —
            // emitted an empty string, which the first consumer would have read
            // as "every row is the same row".
            out.push(Row {
                key: r.key.clone(),
                cells,
            });
        }

        // The live search line, at the BOTTOM and spelled like the app's `:`
        // command bar — `/query` with a block cursor after it.
        //
        // It used to sit above the header, which put a prompt the operator is
        // TYPING INTO at the opposite end of the pane from every other prompt
        // in the console. The `:` line, a rename, a rule being entered: all of
        // them are on the bottom edge. A search that appeared at the top read
        // as a title.
        //
        // Padded down to the last line rather than drawn straight after the
        // data, so a half-empty table does not leave it floating in the middle
        // of the pane.
        if self.showing_search() {
            // On a pane too short for header + data + prompt, a DATA row gives
            // way — never the prompt. `body_h` floors at one row, so the three
            // could add up past a two-row tile, and the renderer truncates from
            // the END: the prompt was the first thing dropped. An operator
            // typing into a field that is not on screen, while every keystroke
            // silently filters the rows, is the worst of the possible outcomes.
            // ONE bound for both the trim and the pad. Computed separately
            // they disagreed: the trim cut the pane to fit and the pad put the
            // rows straight back, so the prompt overflowed anyway.
            let area_h = self.area_h as usize;
            let room = if area_h > 0 {
                area_h.saturating_sub(self.header_rows() + 1)
            } else {
                body_h
            };
            let want = self.header_rows() + room;
            out.truncate(want);
            while out.len() < want {
                out.push(row_of(vec![Cell::text("")]));
            }
            // A TRAILING SPACE means "keys are going HERE", not a `█`.
            //
            // The whole row is toned `Focus`, which resolves to an inverted bar
            // — accent background, page-ground foreground. A `█` drawn in that
            // paints the cell entirely in the FOREGROUND, so the caret came out
            // as a hole the colour of the page inside a blue bar. It is the
            // fifth spelling of the caret this crate retired, at the site
            // `ui::caret`'s own doc names, and it survived because every
            // source-scanning guard listed its files by hand and none listed
            // `grid.rs`.
            //
            // A space on the inverted bar IS the caret — the same picture
            // `ui::caret` draws, reached through the semantic `Cell` layer,
            // which cannot carry a per-character style.
            //
            // A committed query stays on screen as a filter — `showing_search`
            // is true whenever the query is non-empty — but it is no longer
            // capturing, so it must not advertise that it is.
            let line = if self.searching {
                Cell::text(format!("/{} ", self.query)).toned(Tone::Focus)
            } else {
                Cell::text(format!("/{}", self.query)).toned(Tone::Muted)
            };
            out.push(row_of(vec![line]));
        }
        out
    }

    /// The index of `col` within the host's full column list (to read the cell).
    fn source_index(&self, columns: &[Column], col: &Column) -> Option<usize> {
        columns.iter().position(|c| c.key == col.key)
    }

    /// The highlight tone for a cell, if a rule matches (whole-row rules win).
    fn highlight_for(&self, col: &Column, row: &GridRow, columns: &[Column]) -> Option<Tone> {
        for rule in &self.highlights {
            // A rule naming a column that isn't present is skipped, not fatal —
            // a stale/typo'd key must not disable the rules that follow it
            // (matches `filtered`/`poll_alerts`, which also skip-and-continue).
            let Some(target_idx) = columns.iter().position(|c| c.key == rule.col) else {
                continue;
            };
            // A row shorter than the column list is compared as an EMPTY cell
            // rather than skipped, so a rule like `note ne x` still tones the
            // rows that are missing the cell entirely.
            let blank = GridCell::text("");
            let val = row.cells.get(target_idx).unwrap_or(&blank);
            if rule.op.test(val, &rule.value) && (rule.whole_row || rule.col == col.key) {
                return Some(rule.tone);
            }
        }
        None
    }

    fn col_widths(&self, columns: &[Column], vcols: &[&Column], vis: &[&GridRow]) -> Vec<usize> {
        vcols
            .iter()
            .map(|c| {
                let src = self.source_index(columns, c);
                // COLUMNS, not characters: a CJK cell draws twice as wide as it
                // measures by `chars()`, so the budget `window_cols` spends
                // here has to be the budget the renderer actually fills.
                let header = super::super::paint::text::cols(&c.title);
                let data = vis
                    .iter()
                    .filter_map(|r| src.and_then(|s| r.cells.get(s)))
                    .map(|cell| super::super::paint::text::cols(&cell.text))
                    .max()
                    .unwrap_or(0);
                // **NO COLUMN MAY STARVE THE REST.** A column is as wide as its
                // widest visible cell, which is right until one cell is
                // enormous: a Polymarket token id is 78 digits and a Kalshi
                // ticker 59 characters, and `window_cols` then spends the whole
                // horizontal budget on it — the grid drew one column of
                // identifiers and nothing anyone was looking for.
                //
                // A share of the width rather than a fixed number, because the
                // right cap on a wide monitor is not the right cap in a split,
                // and never below 8 or a narrow pane truncates everything to
                // nothing. `render_rows` applies the same rule when it draws;
                // this is the half that decides how many columns FIT.
                let cap = (self.area_w as usize / 3).max(8);
                header.max(data).min(cap)
            })
            .collect()
    }

    /// Which visible columns fit into the width, keeping the cursor column in
    /// view. Returns an inclusive range over `vcols`.
    fn window_cols(&self, widths: &[usize]) -> std::ops::Range<usize> {
        let total = widths.len();
        if total == 0 {
            return 0..0;
        }
        let budget = self.area_w as usize;
        // Grow a window around the cursor column until the budget is used.
        let mut start = self.cur_col(total);
        let mut end = start + 1;
        let mut used = widths[start];
        // Extend right first, then left.
        while end < total && used + 1 + widths[end] <= budget {
            used += 1 + widths[end];
            end += 1;
        }
        while start > 0 && used + 1 + widths[start - 1] <= budget {
            used += 1 + widths[start - 1];
            start -= 1;
        }
        start..end
    }
}

/// The identity a CHROME row carries — the header, the search line, a
/// placeholder.
///
/// A reserved value rather than an empty one, which could collide with a data
/// row whose key is genuinely blank. Named rather than spelled out at each site,
/// because anything asking "is this a data row?" has to agree with `row_of`
/// exactly, and a magic string in three places is three chances not to.
pub(crate) const CHROME_KEY: &str = "__chrome__";

/// A CHROME row. Not data, so it gets [`CHROME_KEY`].
fn row_of(cells: Vec<Cell>) -> Row {
    Row {
        key: CHROME_KEY.into(),
        cells,
    }
}

/// Case-insensitive substring search, without allocating for the ASCII case.
///
/// The search used to lowercase every CELL of every row into a fresh `String`
/// on each pass — one allocation per cell, per frame, per keystroke. Text in a
/// trading console is overwhelmingly ASCII, so that case is done in place and
/// anything else falls back to the allocating path it always used.
fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let (h, n) = (haystack.as_bytes(), needle.as_bytes());
        if n.len() > h.len() {
            return false;
        }
        return h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn parse_rule(v: &Value) -> Option<Rule> {
    let col = v.get("col")?.as_str()?.to_string();
    let op = Op::parse(v.get("op").and_then(Value::as_str).unwrap_or("eq"))?;
    let value = v
        .get("value")
        .map(|x| match x {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    // An ABSENT tone defaults to `warn`; an unknown one is not a rule, and goes
    // to `unparsed` where it is kept verbatim and reported.
    let tone = parse_tone(v.get("tone").and_then(Value::as_str).unwrap_or("warn"))?;
    let whole_row = v
        .get("target")
        .and_then(Value::as_str)
        .map(|t| t.eq_ignore_ascii_case("row"))
        .unwrap_or(false);
    Some(Rule {
        col,
        op,
        value,
        tone,
        whole_row,
    })
}

#[cfg(test)]
mod tests {

    /// **The grid owns what can be done to a row, node actions included.**
    ///
    /// They used to be derived at the menu's call site from the bus and the
    /// pane config, which meant the ACTIONS tab could not see them: an operator
    /// could not switch off a verb their feed offered, because as far as the
    /// tab was concerned it did not exist. The grid is the view over the table
    /// and "what can be done to the row under the cursor" is part of that view.
    #[test]
    fn a_node_action_is_offered_and_can_be_switched_off_like_any_other() {
        use crate::node::schema::ActionSpec;

        let mut g = Grid::from_config(&std::collections::BTreeMap::new());
        g.set_default_actions(&[super::super::action::Action {
            id: "copy".into(),
            label: Some("Copy".into()),
            event: None,
        }]);
        let declared: Vec<ActionSpec> = serde_json::from_value(serde_json::json!([
            { "id": "pause", "label": "Pause" },
            { "id": "rate", "label": "Rate",
              "params": [{ "id": "n", "type": "integer" }] },
        ]))
        .expect("well-formed actions");
        g.set_node_actions("gen", declared);

        let offers = g.row_offers();
        let ids: Vec<&str> = offers.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["pause", "rate", "copy"],
            "the node's verbs lead, then the console-wide ones"
        );
        assert_eq!(
            offers[0].node.as_deref(),
            Some("gen"),
            "an offer says which node declared it"
        );
        assert!(
            offers[1].params.len() == 1,
            "and carries the params that make it a form"
        );
        assert_eq!(
            offers[2].node, None,
            "a console-wide offer belongs to no node"
        );

        // SWITCHED OFF in the ACTIONS tab — the thing that was impossible while
        // node actions were derived somewhere the tab could not reach.
        let mut off = Grid::from_config(
            &[("actions_off".to_string(), serde_json::json!(["pause"]))]
                .into_iter()
                .collect(),
        );
        off.set_node_actions("gen", g.node_actions.clone());
        let offered = off.row_offers();
        let ids: Vec<&str> = offered.iter().map(|o| o.id.as_str()).collect();
        assert!(
            !ids.contains(&"pause"),
            "a node action switched off is still on the menu: {ids:?}"
        );
        assert!(ids.contains(&"rate"), "and the rest are untouched: {ids:?}");
    }
    use super::*;
    use std::collections::BTreeMap;

    fn cols(keys: &[&str]) -> Vec<Column> {
        keys.iter()
            .map(|k| Column {
                key: (*k).into(),
                title: (*k).into(),
                align: Align::Left,
            })
            .collect()
    }

    fn rows(data: &[(&str, &[&str])]) -> Vec<GridRow> {
        data.iter()
            .map(|(k, cs)| GridRow {
                key: (*k).into(),
                cells: cs.iter().map(|s| GridCell::text(*s)).collect(),
            })
            .collect()
    }

    fn chord(c: char) -> Chord {
        Chord {
            code: KeyCode::Char(c),
            ctrl: false,
            alt: false,
        }
    }

    /// Scrolling has to answer to more than vim. Each pair below moves the
    /// cursor identically — the second spelling is the one someone who has never
    /// opened vim reaches for first, in a widget whose whole job is scrolling.
    /// The cursor must be able to reach the BOTTOM of the pane. The window used
    /// to be derived from the cursor and centred it, so `j` scrolled the table
    /// under a cursor pinned to the middle row — the rows below it were
    /// unreachable.
    /// Search stayed case-insensitive when it stopped allocating — including
    /// for the non-ASCII text that still takes the old path.
    #[test]
    fn case_insensitive_search_matches_without_allocating_for_ascii() {
        assert!(contains_ignore_case("RUNNING", "run"));
        assert!(contains_ignore_case("running", "RUN"));
        assert!(contains_ignore_case("BTC-USD", "c-u"));
        assert!(!contains_ignore_case("RUNNING", "stopped"));
        assert!(!contains_ignore_case("ab", "abc"), "needle longer than hay");
        assert!(
            contains_ignore_case("anything", ""),
            "an empty query matches"
        );
        // Non-ASCII falls back to the allocating path and still folds case.
        assert!(contains_ignore_case("ÉCART", "écart"));
        assert!(!contains_ignore_case("ÉCART", "zzz"));
    }

    #[test]
    fn the_cursor_walks_to_the_bottom_before_the_rows_move() {
        let h = 10; // 1 header + 9 data rows
        let body = 9;
        let len = 40;
        // Walking down: the view does not move until the cursor leaves it.
        let mut top = 0;
        for cursor in 0..body {
            top = crate::console::paint::ui::window_start(top, cursor, body, len);
            assert_eq!(top, 0, "row {cursor} is on screen already");
        }
        // One past the bottom scrolls by exactly one row, not by half a page.
        top = crate::console::paint::ui::window_start(top, body, body, len);
        assert_eq!(top, 1);

        // Walking back up behaves the same way in reverse.
        for cursor in (0..body).rev() {
            top = crate::console::paint::ui::window_start(top, cursor, body, len);
        }
        assert_eq!(top, 0, "back to the top, one row at a time");

        // The end is the end: `G` shows the last screenful, never past it.
        let top = crate::console::paint::ui::window_start(0, len - 1, body, len);
        assert_eq!(top, len - body);
        // A list that fits never scrolls at all.
        assert_eq!(crate::console::paint::ui::window_start(5, 3, body, 4), 0);
        let _ = h;
    }

    /// The stored window follows the cursor through the real key path, and a
    /// list that fits never scrolls at all.
    #[test]
    fn the_window_follows_the_cursor_through_the_keys() {
        let c = cols(&["n"]);
        let r: Vec<GridRow> = (0..50)
            .map(|i| GridRow {
                key: i.to_string(),
                cells: vec![GridCell::text(format!("row{i}"))],
            })
            .collect();
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 12); // 11 data rows
        let down = Chord {
            code: KeyCode::Char('j'),
            ctrl: false,
            alt: false,
        };
        for _ in 0..10 {
            g.handle_key(down, &c, &r);
        }
        assert_eq!(g.top, 0, "ten rows down is still on the first screen");
        g.handle_key(down, &c, &r);
        assert_eq!(g.top, 1, "the eleventh scrolls by one");

        // `G` shows the last screenful and no further.
        g.handle_key(
            Chord {
                code: KeyCode::Char('G'),
                ctrl: false,
                alt: false,
            },
            &c,
            &r,
        );
        assert_eq!(g.top, 50 - 11);
        let shown = g.render(&c, &r);
        assert!(
            format!("{shown:?}").contains("row49"),
            "the last row is visible"
        );
    }

    #[test]
    fn page_home_and_end_match_their_vim_spellings() {
        let c = cols(&["n"]);
        let owned: Vec<(String, Vec<String>)> = (0..100)
            .map(|i| (i.to_string(), vec![i.to_string()]))
            .collect();
        let refs: Vec<(&str, Vec<&str>)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.iter().map(String::as_str).collect()))
            .collect();
        let r: Vec<GridRow> = refs
            .iter()
            .map(|(k, cells)| GridRow {
                key: (*k).to_string(),
                cells: cells.iter().map(|t| GridCell::text(*t)).collect(),
            })
            .collect();

        let press = |code: KeyCode, ctrl: bool, first: Option<KeyCode>| {
            let mut g = Grid::from_config(&BTreeMap::new());
            g.set_area(40, 12);
            if let Some(f) = first {
                g.handle_key(
                    Chord {
                        code: f,
                        ctrl: false,
                        alt: false,
                    },
                    &c,
                    &r,
                );
            }
            g.handle_key(
                Chord {
                    code,
                    ctrl,
                    alt: false,
                },
                &c,
                &r,
            );
            g.cursor
        };

        let down = press(KeyCode::Char('d'), true, None);
        assert!(down > 0, "Ctrl-d moved a page: {down}");
        assert_eq!(
            press(KeyCode::PageDown, false, None),
            down,
            "PageDown == C-d"
        );
        assert_eq!(press(KeyCode::End, false, None), 99, "End == G");
        assert_eq!(press(KeyCode::Char('G'), false, None), 99);

        // And back, from the bottom.
        let bottom = Some(KeyCode::Char('G'));
        let up = press(KeyCode::Char('u'), true, bottom);
        assert!(up < 99, "Ctrl-u moved back a page: {up}");
        assert_eq!(press(KeyCode::PageUp, false, bottom), up, "PageUp == C-u");
        assert_eq!(press(KeyCode::Home, false, bottom), 0, "Home == g");
        assert_eq!(press(KeyCode::Char('g'), false, bottom), 0);
    }

    #[test]
    fn cursor_moves_and_clamps() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[
            ("a", &["A", "RUN"]),
            ("b", &["B", "STOP"]),
            ("c", &["C", "RUN"]),
        ]);
        assert_eq!(g.handle_key(chord('j'), &c, &r), GridEvent::Consumed);
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("b"));
        g.handle_key(chord('G'), &c, &r);
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("c"));
        // Past the end stays clamped.
        g.handle_key(chord('j'), &c, &r);
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("c"));
        g.handle_key(chord('g'), &c, &r);
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("a"));
    }

    #[test]
    fn highlight_skips_an_unknown_column_and_still_applies_later_rules() {
        // A rule naming a missing column must be skipped, not abort every rule
        // after it (regression: a `?` used to return None from the whole fn).
        let mut config = BTreeMap::new();
        config.insert(
            "highlights".to_string(),
            serde_json::json!([
                { "col": "gone", "op": "eq", "value": "X", "tone": "warn", "target": "row" },
                { "col": "state", "op": "eq", "value": "STOP", "tone": "danger", "target": "row" }
            ]),
        );
        let g = Grid::from_config(&config);
        let mut g = g;
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["A", "RUN"]), ("b", &["B", "STOP"])]);
        let out = g.render(&c, &r);
        // out[0] = header, out[1] = row a (cursor → Focus), out[2] = row b (STOP).
        let row_b = &out[2];
        assert_eq!(
            row_b.cells[0].tone,
            Tone::Danger,
            "the STOP rule still fires despite the earlier unknown-column rule"
        );
    }

    #[test]
    fn search_line_keeps_the_cursor_row_on_screen() {
        // With the search line shown, the row window must reserve it so the
        // bottom (cursor) row isn't painted past the tile and clipped.
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 5); // header + search + 3 data rows
        let c = cols(&["name"]);
        let data: Vec<(&str, &[&str])> = vec![
            ("a", &["n1"]),
            ("b", &["n2"]),
            ("c", &["n3"]),
            ("d", &["n4"]),
            ("e", &["n5"]),
        ];
        let r = rows(&data);
        g.handle_key(chord('/'), &c, &r); // start typing a search
        g.handle_key(chord('n'), &c, &r); // query "n" matches every row
        g.handle_key(
            Chord {
                code: KeyCode::Enter,
                ctrl: false,
                alt: false,
            },
            &c,
            &r,
        ); // commit: the search line stays shown, keys resume navigating
        g.handle_key(chord('G'), &c, &r); // jump to the last row
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("e"));
        let out = g.render(&c, &r);
        // 5 lines total: search + header + 3 rows — never more than the area.
        assert!(out.len() <= 5, "window never exceeds the tile height");
        // The cursor row (Focus tone) is among the painted rows.
        let has_cursor = out
            .iter()
            .any(|row| row.cells.first().is_some_and(|c| c.tone == Tone::Focus));
        assert!(has_cursor, "the cursor row stays visible while searching");
    }

    #[test]
    fn distinct_alerts_on_the_same_cell_both_fire() {
        // Two rules sharing col/op/value but differing in severity/message must
        // each fire (regression: the dedup key omitted severity+message).
        let mut config = BTreeMap::new();
        config.insert(
            "alerts".to_string(),
            serde_json::json!([
                { "col": "state", "op": "eq", "value": "STOP", "severity": "mid", "message": "watch" },
                { "col": "state", "op": "eq", "value": "STOP", "severity": "high", "message": "halt" }
            ]),
        );
        let mut g = Grid::from_config(&config);
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["A", "STOP"])]);
        let fired = g.poll_alerts(&c, &r);
        assert_eq!(fired.len(), 2, "both distinct rules fire on the same row");
        let msgs: Vec<&str> = fired.iter().map(|f| f.message.as_str()).collect();
        assert!(msgs.contains(&"watch") && msgs.contains(&"halt"));
        // A second poll with no change re-fires nothing (each stays de-duped).
        assert!(g.poll_alerts(&c, &r).is_empty());
    }

    #[test]
    fn modes_transition_directly_without_escaping_first() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[("a", &["A"])]);
        assert_eq!(g.mode, Mode::Normal);
        g.handle_key(chord('v'), &c, &r);
        assert_eq!(g.mode, Mode::Visual);
        // Visual → Edit directly (previously needed Esc → Normal → e).
        g.handle_key(chord('e'), &c, &r);
        assert_eq!(g.mode, Mode::Edit);
        // Edit → Visual directly.
        g.handle_key(chord('v'), &c, &r);
        assert_eq!(g.mode, Mode::Visual);
        // Visual → Edit via `e` too.
        g.handle_key(chord('e'), &c, &r);
        assert_eq!(g.mode, Mode::Edit);
        // Edit → Normal via Esc.
        g.handle_key(
            Chord {
                code: KeyCode::Esc,
                ctrl: false,
                alt: false,
            },
            &c,
            &r,
        );
        assert_eq!(g.mode, Mode::Normal);
    }

    #[test]
    fn search_filters_rows() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        g.handle_key(chord('/'), &c, &r);
        for ch in "bo".chars() {
            g.handle_key(chord(ch), &c, &r);
        }
        // Only Bob matches; the cursor lands on it.
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("b"));
        // Esc clears the search.
        g.handle_key(
            Chord {
                code: KeyCode::Esc,
                ctrl: false,
                alt: false,
            },
            &c,
            &r,
        );
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("a"));
    }

    #[test]
    fn cursor_row_is_focus_toned_and_header_present() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        let out = g.render(&c, &r);
        // header + 2 rows
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].cells[0].text, "NAME");
        assert!(out[1].cells.iter().all(|cell| cell.tone == Tone::Focus));
        assert!(out[2].cells.iter().all(|cell| cell.tone == Tone::Text));
    }

    #[test]
    fn highlight_rule_tones_matching_cells() {
        let cfg: BTreeMap<String, Value> = serde_json::from_value(serde_json::json!({
            "highlights": [ {"col":"state","op":"eq","value":"STOP","tone":"danger","target":"row"} ]
        }))
        .unwrap();
        let mut g = Grid::from_config(&cfg);
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        // Move cursor off row "b" so the highlight (not the cursor) tones it.
        let out = g.render(&c, &r);
        // out[2] is row "b" (STOP) → whole row danger.
        assert!(out[2].cells.iter().all(|cell| cell.tone == Tone::Danger));
    }

    #[test]
    fn hidden_columns_are_dropped() {
        let cfg: BTreeMap<String, Value> = serde_json::from_value(serde_json::json!({
            "hidden": ["state"]
        }))
        .unwrap();
        let mut g = Grid::from_config(&cfg);
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"])]);
        let out = g.render(&c, &r);
        assert_eq!(out[0].cells.len(), 1, "only 'name' column shows");
        assert_eq!(out[0].cells[0].text, "NAME");
    }

    /// **The verbs the CONSOLE drives keep the same books `handle_key` does.**
    ///
    /// The console deliberately does not call `handle_key` — the table's keys
    /// are trie bindings, so they can be rebound, counted and listed — and it
    /// drives `move_cursor`/`cursor_to_end`/`move_col` instead. While the
    /// identity and window bookkeeping lived inside `handle_key`, that whole
    /// path skipped it: `sel` was never written, so a point landing between two
    /// keystrokes moved the selection out from under the operator, and `top`
    /// never advanced, so the window was re-derived from the cursor on every
    /// frame and pinned the bar to the pane's last line.
    #[test]
    fn the_cursor_verbs_the_console_drives_remember_the_row_and_carry_the_window() {
        let c = cols(&["name"]);

        // IDENTITY. Cursor on "c", then a row arrives ahead of it.
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let before = rows(&[("b", &["B"]), ("c", &["C"]), ("d", &["D"])]);
        g.move_cursor(1, &c, &before);
        assert_eq!(g.selected_key(&c, &before).as_deref(), Some("c"));
        let after = rows(&[("a", &["A"]), ("b", &["B"]), ("c", &["C"]), ("d", &["D"])]);
        assert_eq!(
            g.selected_key(&c, &after).as_deref(),
            Some("c"),
            "the selection followed the ROW, not the index it happened to be at"
        );

        // WINDOW. Down past the end of the body, then back up: the bar walks up
        // the pane. With `top` stuck at 0 it stays welded to the bottom line
        // and the rows scroll under it instead.
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 12);
        let many: Vec<GridRow> = (0..50)
            .map(|i| GridRow {
                key: format!("r{i:02}"),
                cells: vec![GridCell::text(format!("r{i:02}"))],
            })
            .collect();
        for _ in 0..20 {
            g.move_cursor(1, &c, &many);
        }
        for _ in 0..5 {
            g.move_cursor(-1, &c, &many);
        }
        let out = g.render(&c, &many);
        let at = out
            .iter()
            .position(|r| r.cells[0].text.trim() == "r15")
            .expect("the cursor row is on screen");
        assert!(
            at + 1 < out.len(),
            "the cursor is welded to the last drawn row: {:?}",
            out.iter()
                .map(|r| r.cells[0].text.clone())
                .collect::<Vec<_>>()
        );
    }

    fn chord_key(code: KeyCode) -> Chord {
        Chord {
            code,
            ctrl: false,
            alt: false,
        }
    }

    #[test]
    fn visual_mode_selects_a_range_and_submits() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[("a", &["A"]), ("b", &["B"]), ("c", &["C"]), ("d", &["D"])]);
        // Enter visual on row 0, extend down two rows → selection {a,b,c}.
        assert_eq!(g.handle_key(chord('v'), &c, &r), GridEvent::Consumed);
        assert_eq!(g.mode_str(), "visual");
        g.handle_key(chord('j'), &c, &r);
        g.handle_key(chord('j'), &c, &r);
        // Selected rows (not the cursor) render with the Selected tone.
        let out = g.render(&c, &r);
        // out: header + 4 rows; rows a,b are selected, c is cursor.
        assert_eq!(out[1].cells[0].tone, Tone::Selected, "row a selected");
        assert_eq!(out[2].cells[0].tone, Tone::Selected, "row b selected");
        assert_eq!(out[3].cells[0].tone, Tone::Focus, "row c is the cursor");
        // Submit yields the three selected keys and returns to normal.
        let ev = g.handle_key(chord('y'), &c, &r);
        assert_eq!(
            ev,
            GridEvent::Submit(vec!["a".into(), "b".into(), "c".into()])
        );
        assert_eq!(g.mode_str(), "normal");
    }

    /// `:search` run during VISUAL mode drops the anchor with the cursor.
    ///
    /// Regression: `set_query` cleared `cursor`/`sel` — "a new query is a new
    /// list" — and left `anchor`/`anchor_key` naming rows from the old one. The
    /// interactive `/` prompt is guarded to Normal mode, but `:search` is not:
    /// a grid does not capture keys in Visual, so `:` falls through to the
    /// command line. `resolve_cursor` then CLAMPED the stale anchor into the new
    /// list, so `y` handed the host a span of search results the operator had
    /// never highlighted.
    #[test]
    fn a_search_during_visual_mode_does_not_repoint_the_selection() {
        let c = cols(&["name", "state"]);
        let r: Vec<GridRow> = (0..12)
            .map(|i| GridRow {
                key: format!("r{i}"),
                cells: vec![
                    GridCell::text(format!("n{i}")),
                    GridCell::text(if i % 4 == 0 { "RUN" } else { "STOP" }),
                ],
            })
            .collect();

        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 20);
        // Cursor to r6, then select down to r9.
        for _ in 0..6 {
            g.handle_key(chord('j'), &c, &r);
        }
        g.handle_key(chord('v'), &c, &r);
        for _ in 0..3 {
            g.handle_key(chord('j'), &c, &r);
        }
        assert_eq!(g.mode_str(), "visual");

        // `:search RUN` — matching r0, r4, r8, none of them the marked rows.
        g.set_query("RUN");
        let ev = g.handle_key(chord('y'), &c, &r);
        match ev {
            // EMPTY. The rows the operator marked are not in this list, so
            // there is nothing to yank — which is the honest answer. What must
            // not happen is what did: a span of search results the operator
            // never highlighted, handed to the host as their selection.
            GridEvent::Submit(keys) => assert!(
                keys.is_empty(),
                "a stale anchor re-pointed the selection at {keys:?}"
            ),
            other => panic!("expected Submit, got {other:?}"),
        }
    }

    #[test]
    fn edit_mode_toggles_columns_and_emits_config() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"])]);
        // `e` enters edit mode. The pane keeps rendering its DATA — the config
        // editor is the floating modal now, so the rows being configured stay
        // visible instead of being replaced by a sectioned editor.
        assert_eq!(g.handle_key(chord('e'), &c, &r), GridEvent::Consumed);
        assert_eq!(g.mode_str(), "edit");
        let out = g.render(&c, &r);
        assert_eq!(out[0].cells[0].text, "NAME", "still the data header");
        assert!(
            out.iter()
                .any(|row| row.cells.iter().any(|c| c.text == "Ada")),
            "the data is still on screen while editing: {out:?}"
        );
        // Move to 'state' and toggle it hidden → ConfigChanged with hidden set.
        g.handle_key(chord('j'), &c, &r);
        let ev = g.handle_key(chord_key(KeyCode::Char(' ')), &c, &r);
        match ev {
            GridEvent::ConfigChanged(cfg) => {
                let hidden = cfg["hidden"].as_array().unwrap();
                assert_eq!(hidden, &vec![serde_json::json!("state")]);
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
        // Back to normal; the hidden column is gone from the table.
        g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        assert_eq!(g.mode_str(), "normal");
        let out = g.render(&c, &r);
        assert_eq!(out[0].cells.len(), 1, "state column hidden: {:?}", out[0]);
        assert_eq!(out[0].cells[0].text, "NAME");
    }

    /// A rendered row carries the identity of the row it came from.
    ///
    /// `widget::Row::key` is documented as a stable identity "so selection
    /// holds under refresh", and the grid — the one place that has the
    /// identity — emitted an empty string for every row.
    #[test]
    fn rendered_rows_carry_their_identity_out() {
        let c = cols(&["name"]);
        let r = rows(&[("bot-a", &["Ada"]), ("bot-b", &["Bob"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(20, 10);
        let out = g.render(&c, &r);
        assert_eq!(out[0].key, CHROME_KEY, "the header is not a data row");
        assert_eq!(
            out.iter()
                .skip(1)
                .map(|x| x.key.as_str())
                .collect::<Vec<_>>(),
            vec!["bot-a", "bot-b"]
        );
    }

    /// The prompt survives a pane too short to hold everything, and a DATA row
    /// gives way instead. An operator typing into a field that is not on screen
    /// — while every keystroke filters the rows — is the worst outcome
    /// available.
    #[test]
    fn a_short_pane_drops_a_data_row_not_the_prompt() {
        let c = cols(&["asset"]);
        let data = rows(&[("r1", &["AAA"]), ("r2", &["AAB"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 2); // header + one more line, and a search open
        g.handle_key(chord('/'), &c, &data);
        g.handle_key(chord('a'), &c, &data);

        let out = g.render(&c, &data);
        assert!(
            out.len() <= 2,
            "emitted {} rows for a 2-row pane — the renderer truncates from the \
             END, so the extra would cost the prompt",
            out.len()
        );
        assert!(
            out.last().expect("rows").cells[0].text.starts_with('/'),
            "the prompt is the surviving last row: {:?}",
            out.iter().map(|r| &r.cells[0].text).collect::<Vec<_>>()
        );
    }

    /// A COMMITTED query keeps filtering and stays on screen, but must stop
    /// advertising that it is capturing keys.
    #[test]
    fn a_committed_query_drops_the_caret() {
        let c = cols(&["asset"]);
        let data = rows(&[("r1", &["AAA"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        g.handle_key(chord('/'), &c, &data);
        g.handle_key(chord('a'), &c, &data);
        let typing = g.render(&c, &data).last().expect("prompt").cells[0].clone();
        assert_eq!(typing.text, "/a ");
        assert_eq!(typing.tone, Tone::Focus);

        g.handle_key(
            Chord {
                code: KeyCode::Enter,
                ctrl: false,
                alt: false,
            },
            &c,
            &data,
        );
        let committed = g.render(&c, &data).last().expect("prompt").cells[0].clone();
        assert_eq!(
            committed.text, "/a",
            "no block cursor once the keys go elsewhere"
        );
        assert_eq!(
            committed.tone,
            Tone::Muted,
            "it reads as a filter, not a prompt"
        );
    }

    /// A click on the SEARCH PROMPT must not move the cursor.
    #[test]
    fn clicking_the_search_prompt_is_a_no_op() {
        let c = cols(&["asset"]);
        let data: Vec<GridRow> = (0..100)
            .map(|i| GridRow {
                key: format!("r{i}"),
                cells: vec![GridCell::text("a")],
            })
            .collect();
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        g.handle_key(chord('/'), &c, &data);
        g.handle_key(chord('a'), &c, &data);
        let before = g.selected_key(&c, &data);
        // dy 9 is the last line of a 10-row pane — the prompt itself.
        assert!(
            !g.click_row(9, &c, &data),
            "the prompt is not a row: cursor went to {:?}",
            g.selected_key(&c, &data)
        );
        assert_eq!(g.selected_key(&c, &data), before);
    }

    /// A visual selection must not GROW on its own while the stream runs.
    #[test]
    fn a_visual_selection_at_the_live_edge_does_not_grow_by_itself() {
        let c = cols(&["asset"]);
        let before = rows(&[("r2", &["b"]), ("r1", &["a"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        // Start a visual selection at the live edge — one row.
        g.handle_key(chord('v'), &c, &before);
        assert_eq!(
            g.render(&c, &before)
                .iter()
                .filter(|r| r.cells.iter().any(|x| x.tone == Tone::Selected))
                .count(),
            0
        );

        // A row streams in. The operator has pressed nothing.
        let after = rows(&[("r3", &["c"]), ("r2", &["b"]), ("r1", &["a"])]);
        let painted = g
            .render(&c, &after)
            .iter()
            .filter(|r| {
                r.cells
                    .iter()
                    .any(|x| x.tone == Tone::Selected || x.tone == Tone::Focus)
            })
            .count();
        assert_eq!(
            painted, 1,
            "the selection grew without a keypress: {painted} rows are marked"
        );
    }

    /// The search line is the LAST row and reads like the app's `:` bar.
    ///
    /// It used to sit above the header — a prompt the operator types into, at
    /// the opposite end of the pane from every other prompt in the console.
    #[test]
    fn the_search_line_sits_at_the_bottom_and_looks_like_the_command_bar() {
        let c = cols(&["asset"]);
        let data = rows(&[("r1", &["BTC"]), ("r2", &["ETH"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 8);
        g.handle_key(chord('/'), &c, &data);
        for ch in "et".chars() {
            g.handle_key(chord(ch), &c, &data);
        }

        let out = g.render(&c, &data);
        let last = out.last().expect("rows were rendered");
        assert_eq!(
            last.cells[0].text, "/et ",
            "the query with a caret after it — a trailing SPACE on the inverted \
             bar, which is what `ui::caret` draws too; a `█` here paints the \
             cell in the page ground and reads as a hole"
        );
        assert_eq!(last.cells[0].tone, Tone::Focus);
        // And nowhere else — least of all above the header.
        assert_eq!(
            out.iter()
                .filter(|r| r.cells[0].text.starts_with('/'))
                .count(),
            1
        );
        assert!(
            out[0].cells[0].text.contains("ASSET"),
            "the header is the first row again: {:?}",
            out[0].cells[0].text
        );
    }

    /// A click while searching must still land on the row under the pointer.
    ///
    /// `chrome_rows` counted the search line and was used BOTH to size the body
    /// and to say how far down the data starts. With the line moved to the
    /// bottom those stopped being the same number, and reusing one for both
    /// would put every click one row off for as long as a search was open.
    #[test]
    fn a_click_lands_on_the_right_row_while_searching() {
        let c = cols(&["asset"]);
        let data = rows(&[("r1", &["AAA"]), ("r2", &["AAB"]), ("r3", &["AAC"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);

        // Not searching: dy=1 is the first data row.
        g.click_row(1, &c, &data);
        assert_eq!(g.selected_key(&c, &data).as_deref(), Some("r1"));
        g.click_row(3, &c, &data);
        assert_eq!(g.selected_key(&c, &data).as_deref(), Some("r3"));

        // Searching (all three still match): the same dy means the same row.
        g.handle_key(chord('/'), &c, &data);
        g.handle_key(chord('a'), &c, &data);
        g.click_row(1, &c, &data);
        assert_eq!(
            g.selected_key(&c, &data).as_deref(),
            Some("r1"),
            "the search line is below the data and must not shift it down"
        );
        g.click_row(3, &c, &data);
        assert_eq!(g.selected_key(&c, &data).as_deref(), Some("r3"));
    }

    /// At the TOP the cursor follows the STREAM, not a row.
    ///
    /// The bug this fixes: touch the cursor at all — `j` then `k` back to the
    /// top — and it latched onto that row by identity. A prepending source then
    /// pushed it down one place per tick, so the operator drifted into history
    /// without pressing anything. Keep pressing `j` and you reach the oldest
    /// row, where the viewport pins and the table looks like it stopped
    /// streaming; it had not, the operator had just been carried away from
    /// where rows arrive.
    #[test]
    fn the_cursor_at_the_top_follows_the_stream() {
        let c = cols(&["asset"]);
        let before = rows(&[("r2", &["b"]), ("r1", &["a"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.follow_stream(); // this grid's source prepends
        g.set_area(20, 10);
        // Down and back up: the cursor has been TOUCHED, which is what used to
        // latch it.
        g.handle_key(chord('j'), &c, &before);
        g.handle_key(chord('k'), &c, &before);
        assert_eq!(g.selected_key(&c, &before).as_deref(), Some("r2"));

        let after = rows(&[
            ("r4", &["d"]),
            ("r3", &["c"]),
            ("r2", &["b"]),
            ("r1", &["a"]),
        ]);
        assert_eq!(
            g.selected_key(&c, &after).as_deref(),
            Some("r4"),
            "the top of the list IS the live edge — it must not drift to r2"
        );
        // And the bar is drawn on the newest row, so the pane visibly streams.
        let out = g.render(&c, &after);
        let bar: Vec<&str> = out
            .iter()
            .filter(|r| r.cells.iter().any(|c| c.tone == Tone::Focus))
            .flat_map(|r| r.cells.iter().map(|c| c.text.as_str()))
            .collect();
        assert!(
            bar.contains(&"d"),
            "the cursor bar is on the newest row: {bar:?}"
        );
    }

    /// Visual mode on a STREAMING grid: what is drawn and what is yanked are
    /// the same rows, whichever way the anchor resolves.
    ///
    /// The two halves resolve independently — `render` goes through
    /// `selection_range(&vis)` and `selected_keys` calls it too — so this pins
    /// that they agree while rows PREPEND underneath them, which is when they
    /// would come apart.
    #[test]
    fn a_visual_selection_on_a_streaming_grid_yanks_what_it_highlights() {
        let c = cols(&["asset"]);
        let before = rows(&[("r3", &["c"]), ("r2", &["b"]), ("r1", &["a"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.follow_stream();
        g.set_area(20, 10);

        // Anchor OFF the live edge — move down first, so the anchor is an
        // identity rather than "row 0 means follow the newest".
        g.handle_key(chord('j'), &c, &before); // on r2
        g.handle_key(chord('v'), &c, &before); // anchor r2
        g.handle_key(chord('j'), &c, &before); // extend to r1
        assert_eq!(g.selected_keys(&c, &before), vec!["r2", "r1"]);

        // Two rows arrive at the top. The selection is anchored by identity, so
        // it still names the same two rows and has not grown.
        let after = rows(&[
            ("r5", &["e"]),
            ("r4", &["d"]),
            ("r3", &["c"]),
            ("r2", &["b"]),
            ("r1", &["a"]),
        ]);
        assert_eq!(
            g.selected_keys(&c, &after),
            vec!["r2", "r1"],
            "the selection held its rows while the stream grew above it"
        );

        // And the DRAWN band is those same rows — the two resolve separately,
        // so a drift would hand the host rows the operator never saw selected.
        // The cursor row inside the band wears `Focus` and the rest `Selected`,
        // so "highlighted" is either.
        let drawn: Vec<String> = g
            .render(&c, &after)
            .iter()
            .filter(|r| {
                r.cells
                    .iter()
                    .any(|cell| matches!(cell.tone, Tone::Selected | Tone::Focus))
            })
            .map(|r| r.cells[0].text.clone())
            .collect();
        assert_eq!(drawn, vec!["b".to_string(), "a".to_string()], "same rows");
    }

    /// `h`/`l` moved a column cursor that nothing ever drew — it was read only
    /// to decide the horizontal scroll window, so on a table whose columns all
    /// fit, pressing `l` changed nothing visible and columns read as
    /// unselectable. It is now marked in the header AND down the grid.
    #[test]
    fn the_current_column_is_marked_in_the_header_and_down_the_grid() {
        let c = cols(&["asset", "price", "qty"]);
        let data = rows(&[("r1", &["BTC", "1", "2"]), ("r2", &["ETH", "3", "4"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(60, 10);

        let head = |g: &Grid| {
            g.render(&c, &data)
                .into_iter()
                .find(|r| r.cells.iter().any(|x| x.text == "ASSET"))
                .expect("a header row")
        };
        // A fresh grid marks its ROW, so no column stands out — a lit header
        // beside the row bar is a second answer to "what am I on".
        let h = head(&g);
        assert!(
            h.cells.iter().all(|x| x.tone == Tone::Muted),
            "no column is marked while the row is: {h:?}"
        );

        // `l` marks the column, in the header and in every data row.
        g.handle_key(chord('l'), &c, &data);
        let h = head(&g);
        assert_eq!(h.cells[0].tone, Tone::Muted, "not this one");
        assert_ne!(h.cells[1].tone, Tone::Muted, "PRICE is current now");
        // The header marker is never `Focus` (the row cursor's bar) — that
        // would draw a header as a row.
        assert_ne!(h.cells[1].tone, Tone::Focus);

        let body: Vec<Row> = g
            .render(&c, &data)
            .into_iter()
            .filter(|r| r.key == "r1" || r.key == "r2")
            .collect();
        assert_eq!(body.len(), 2, "both rows drawn");
        // The column wears the SAME tone the row cursor does — it is the same
        // statement, and only one of them is ever on screen.
        for r in &body {
            assert_eq!(r.cells[1].tone, Tone::Focus, "the column band: {r:?}");
            assert_ne!(r.cells[0].tone, Tone::Focus, "and only that column");
        }
        // No full ROW is marked while the column is the marked axis — one mark
        // at a time, down the grid instead of across it.
        assert!(
            body.iter()
                .all(|r| !r.cells.iter().all(|x| x.tone == Tone::Focus)),
            "no row bar while the column is marked: {body:?}"
        );

        g.handle_key(chord('h'), &c, &data);
        assert_ne!(head(&g).cells[0].tone, Tone::Muted, "`h` walks it back");

        // `k`/`j` hand the mark back to the row.
        g.handle_key(chord('j'), &c, &data);
        let h = head(&g);
        assert!(
            h.cells.iter().all(|x| x.tone == Tone::Muted),
            "the column mark went with the motion: {h:?}"
        );
        let marked = g
            .render(&c, &data)
            .into_iter()
            .filter(|r| r.cells.iter().any(|x| x.tone == Tone::Focus))
            .count();
        assert_eq!(marked, 1, "exactly one row bar");
    }

    /// `Esc` clears the mark — and with it the selection a host can act on.
    ///
    /// The two go together on purpose. Clearing the bar while leaving the
    /// cursor armed would leave `d` deleting a row the operator can no longer
    /// see selected, which is the failure the mark exists to prevent.
    #[test]
    fn esc_clears_the_mark_and_the_selection_with_it() {
        let c = cols(&["asset", "price"]);
        let data = rows(&[("r1", &["BTC", "1"]), ("r2", &["ETH", "3"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(60, 10);

        g.handle_key(chord('j'), &c, &data);
        assert_eq!(g.selected_key(&c, &data).as_deref(), Some("r2"));

        assert_eq!(
            g.handle_key(chord_key(KeyCode::Esc), &c, &data),
            GridEvent::Consumed,
            "esc took the key"
        );
        assert_eq!(
            g.selected_key(&c, &data),
            None,
            "nothing is selected, so a host's row action has nothing to act on"
        );
        let drawn = g.render(&c, &data);
        assert!(
            drawn
                .iter()
                .all(|r| r.cells.iter().all(|x| x.tone != Tone::Focus)),
            "and no bar is drawn: {drawn:?}"
        );

        // A second Esc has nothing to clear, so it goes to the tile layer —
        // otherwise a grid would swallow the key that closes an overlay.
        assert_eq!(
            g.handle_key(chord_key(KeyCode::Esc), &c, &data),
            GridEvent::Ignored
        );

        // Any motion brings it back, and so does a click.
        g.handle_key(chord('k'), &c, &data);
        assert!(g.selected_key(&c, &data).is_some(), "a motion re-marks it");
        g.handle_key(chord_key(KeyCode::Esc), &c, &data);
        assert_eq!(g.selected_key(&c, &data), None);
        g.click_row(1, &c, &data);
        assert!(
            g.selected_key(&c, &data).is_some(),
            "clicking a row marks it, even the one already under the cursor"
        );
    }

    /// Without `follow_stream`, row 0 holds its ROW like any other.
    ///
    /// The tailing rule is right for a prepending source and wrong everywhere
    /// else: a records table that repolls must not let a new arrival at index 0
    /// slide a different record under a cursor the operator is about to press
    /// `e` on — that opened the edit form on the wrong record and saved to it.
    #[test]
    fn a_non_streaming_grid_holds_its_row_at_the_top() {
        let c = cols(&["asset"]);
        let before = rows(&[("r2", &["b"]), ("r1", &["a"])]);
        let mut g = Grid::from_config(&BTreeMap::new()); // no follow_stream
        g.set_area(20, 10);
        g.handle_key(chord('j'), &c, &before);
        g.handle_key(chord('k'), &c, &before);
        assert_eq!(g.selected_key(&c, &before).as_deref(), Some("r2"));

        // A new record arrives at the front between polls.
        let after = rows(&[("r3", &["c"]), ("r2", &["b"]), ("r1", &["a"])]);
        assert_eq!(
            g.selected_key(&c, &after).as_deref(),
            Some("r2"),
            "the record the operator selected must not slide out from under them"
        );
    }

    /// The cursor is a ROW, not a position. A streaming source prepends, so a
    /// positional cursor crawled away from the row the operator chose — at the
    /// rate rows arrived — and the bar ended up on a row that did not exist
    /// when they pressed `j`.
    #[test]
    fn the_cursor_holds_its_row_when_the_list_grows_underneath() {
        let c = cols(&["asset"]);
        let before = rows(&[("r3", &["c"]), ("r2", &["b"]), ("r1", &["a"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(20, 10);
        g.handle_key(chord('j'), &c, &before); // cursor onto r2
        assert_eq!(g.selected_key(&c, &before).as_deref(), Some("r2"));

        // Two new rows arrive at the FRONT, the way a stream delivers them.
        let after = rows(&[
            ("r5", &["e"]),
            ("r4", &["d"]),
            ("r3", &["c"]),
            ("r2", &["b"]),
            ("r1", &["a"]),
        ]);
        assert_eq!(
            g.selected_key(&c, &after).as_deref(),
            Some("r2"),
            "same row, new position"
        );
        // And the bar is drawn on it, not on whatever slid into index 1.
        let out = g.render(&c, &after);
        let bar: Vec<&str> = out
            .iter()
            .filter(|r| r.cells.iter().all(|cell| cell.tone == Tone::Focus))
            .map(|r| r.cells[0].text.as_str())
            .collect();
        assert_eq!(bar, vec!["b"], "the focus bar is on r2: {out:?}");
        // A move continues from where the operator sees the bar.
        g.handle_key(chord('j'), &c, &after);
        assert_eq!(g.selected_key(&c, &after).as_deref(), Some("r1"));

        // When the row genuinely goes away, the index is the fallback.
        let gone = rows(&[("r5", &["e"]), ("r4", &["d"])]);
        assert!(
            g.selected_key(&c, &gone).is_some(),
            "still points at a row that exists"
        );
    }

    /// A visual selection is a set of ROWS. A refresh between `v` and `y` used
    /// to hand the host whatever now sat between the two indices — rows the
    /// operator had never highlighted.
    #[test]
    fn a_visual_selection_survives_a_refresh_that_reorders_the_rows() {
        let c = cols(&["asset"]);
        let before = rows(&[("r3", &["c"]), ("r2", &["b"]), ("r1", &["a"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(20, 10);
        g.handle_key(chord('j'), &c, &before); // onto r2
        g.handle_key(chord('v'), &c, &before); // anchor on r2
        g.handle_key(chord('j'), &c, &before); // extend to r1

        let after = rows(&[
            ("r5", &["e"]),
            ("r4", &["d"]),
            ("r3", &["c"]),
            ("r2", &["b"]),
            ("r1", &["a"]),
        ]);
        let ev = g.handle_key(chord('y'), &c, &after);
        match ev {
            GridEvent::Submit(keys) => assert_eq!(
                keys,
                vec!["r2".to_string(), "r1".to_string()],
                "the rows that were highlighted, not the positions"
            ),
            other => panic!("expected Submit, got {other:?}"),
        }
    }

    /// A rule orders by the VALUE a cell renders, not by its rendering.
    ///
    /// The shipped bug: the runs widget renders `total_return: 0.021` as
    /// `+2.10%`, which does not parse as a float, so `gt`/`lt` fell through to
    /// bytewise ordering — `'+'` (0x2B) sorts below `'0'` (0x30) — and
    /// `return lt 0` matched EVERY profitable run. As a filter that blanked the
    /// grid; as a highlight it painted the whole book red; as an alert it paged
    /// high severity once per row.
    #[test]
    fn rules_compare_the_value_a_cell_renders_not_its_formatting() {
        let c = cols(&["id", "return"]);
        // Exactly what RunsWidget builds: formatted text carrying its value.
        let r = vec![
            GridRow {
                key: "win".into(),
                cells: vec![GridCell::text("win"), GridCell::text("+2.10%").valued(2.10)],
            },
            GridRow {
                key: "loss".into(),
                cells: vec![
                    GridCell::text("loss"),
                    GridCell::text("-3.00%").valued(-3.00),
                ],
            },
        ];

        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        g.handle_key(chord('e'), &c, &r);
        g.handle_key(chord('f'), &c, &r);
        typ(&mut g, "return lt 0", &c, &r);
        g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        g.handle_key(chord_key(KeyCode::Enter), &c, &r); // leave edit mode

        let out = g.render(&c, &r);
        assert_eq!(out.len(), 2, "header + only the losing run: {out:?}");
        assert!(out[1].cells.iter().any(|cell| cell.text == "loss"));

        // And the other direction, on the alert path — the one that pages.
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        g.handle_key(chord('e'), &c, &r);
        g.handle_key(chord('a'), &c, &r);
        typ(&mut g, "return lt 0 high drawdown", &c, &r);
        g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        let fired = g.poll_alerts(&c, &r);
        assert_eq!(fired.len(), 1, "only the loss crosses: {fired:?}");
        assert_eq!(fired[0].row, "loss");
    }

    /// A cell whose host never declared a value still orders numerically when
    /// its text plainly IS a number — the safety net under the declaration, for
    /// JSON sources. Text that is not a number keeps
    /// lexicographic order, which is what `id gt r5` means.
    #[test]
    fn undeclared_numbers_parse_out_of_the_text_and_words_stay_lexicographic() {
        let money = GridCell::text("$1,200.00");
        assert!(Op::Gt.test(&money, "1000"));
        assert!(!Op::Lt.test(&money, "1000"));
        let pct = GridCell::text("+2.10%");
        assert!(Op::Gt.test(&pct, "0"));
        assert!(!Op::Lt.test(&pct, "0"));
        // Not a number on either side: bytewise, as before.
        let word = GridCell::text("running");
        assert!(Op::Gt.test(&word, "aborted"));
        assert!(Op::Lt.test(&word, "stopped"));
        // A declared value wins over anything the text says.
        let odd = GridCell::text("two hundred").valued(200.0);
        assert!(Op::Gt.test(&odd, "100"));
    }

    // Type a string into an open prompt (each char via handle_key).
    fn typ(g: &mut Grid, s: &str, c: &[Column], r: &[GridRow]) {
        for ch in s.chars() {
            g.handle_key(chord_key(KeyCode::Char(ch)), c, r);
        }
    }

    #[test]
    fn edit_add_filter_persists_and_filters_rows() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        g.handle_key(chord('e'), &c, &r); // edit mode
        g.handle_key(chord('f'), &c, &r); // open filter prompt
        assert_eq!(g.mode_str(), "filter?");
        typ(&mut g, "state = RUN", &c, &r);
        let ev = g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        // The change persists to config…
        match ev {
            GridEvent::ConfigChanged(cfg) => {
                let f = &cfg["filters"].as_array().unwrap()[0];
                assert_eq!(f["col"], "state");
                assert_eq!(f["op"], "eq");
                assert_eq!(f["value"], "RUN");
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
        // …and only the matching row survives in normal mode.
        g.handle_key(chord_key(KeyCode::Enter), &c, &r); // exit edit
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("a"));
        let out = g.render(&c, &r);
        // header + exactly one data row (Ada / RUN)
        assert_eq!(out.len(), 2, "one row passes the filter: {out:?}");
        assert!(out[1].cells.iter().any(|cell| cell.text == "Ada"));
    }

    #[test]
    fn edit_add_highlight_and_alert() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        g.handle_key(chord('e'), &c, &r);
        // Highlight: STOP rows danger.
        g.handle_key(chord('h'), &c, &r);
        typ(&mut g, "state = STOP danger row", &c, &r);
        g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        // Alert: a bad state.
        g.handle_key(chord('a'), &c, &r);
        typ(&mut g, "state = STOP high halt", &c, &r);
        let ev = g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        match ev {
            GridEvent::ConfigChanged(cfg) => {
                assert_eq!(cfg["highlights"].as_array().unwrap().len(), 1);
                let a = &cfg["alerts"].as_array().unwrap()[0];
                assert_eq!(a["severity"], "high");
                assert_eq!(a["message"], "halt");
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
        // The highlight tones the (non-cursor) STOP row danger.
        g.handle_key(chord_key(KeyCode::Enter), &c, &r); // exit edit
        let out = g.render(&c, &r);
        assert!(out[2].cells.iter().all(|cell| cell.tone == Tone::Danger));
    }

    #[test]
    fn edit_invalid_rule_does_not_commit_and_says_why() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[("a", &["Ada"])]);
        g.handle_key(chord('e'), &c, &r);
        g.handle_key(chord('f'), &c, &r);
        typ(&mut g, "garbage", &c, &r);
        // A non-parsing rule emits no config change, and the prompt STAYS —
        // holding what was typed and the grammar it did not match, so the fix
        // is an edit rather than retyping the rule blind.
        let ev = g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        assert_eq!(ev, GridEvent::Consumed);
        assert_eq!(g.mode_str(), "filter?", "the prompt is still open");
        let p = g.prompt().expect("prompt open");
        assert_eq!(p.buf, "garbage", "what was typed is kept");
        assert!(p.error.expect("a reason").contains("col op value"));
        // Typing again clears the refusal; Esc abandons the rule.
        g.handle_key(chord_key(KeyCode::Backspace), &c, &r);
        assert!(g.prompt().expect("still open").error.is_none());
        g.handle_key(chord_key(KeyCode::Esc), &c, &r);
        assert_eq!(g.mode_str(), "edit", "Esc closes the prompt");
        // No filter was added.
        g.handle_key(chord_key(KeyCode::Enter), &c, &r); // exit edit
        assert_eq!(g.render(&c, &r).len(), 2, "row still shows (no filter)");
    }

    /// A rule naming a column that does not exist is refused where it is
    /// WRITTEN. It used to be accepted and persisted, then fail differently and
    /// silently in each rule kind: a filter matched every row, an alert never
    /// fired, a highlight toned nothing. One typo, no message.
    #[test]
    fn a_rule_naming_an_unknown_column_is_refused_at_the_prompt() {
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"])]);
        for (open, text) in [
            ('f', "stat = RUN"),
            ('h', "stat = RUN danger row"),
            ('a', "stat = RUN high halt"),
        ] {
            let mut g = Grid::from_config(&BTreeMap::new());
            g.set_area(40, 10);
            g.handle_key(chord('e'), &c, &r);
            g.handle_key(chord(open), &c, &r);
            typ(&mut g, text, &c, &r);
            let ev = g.handle_key(chord_key(KeyCode::Enter), &c, &r);
            assert_eq!(ev, GridEvent::Consumed, "{text} committed nothing");
            let p = g.prompt().unwrap_or_else(|| panic!("{text}: prompt open"));
            let why = p.error.unwrap_or_else(|| panic!("{text}: a reason"));
            assert!(why.contains("no column `stat`"), "{text}: {why}");
            assert!(why.contains("name, state"), "{text}: names the real ones");
            // Nothing reached the config.
            let cfg = g.config_json();
            for key in ["filters", "highlights", "alerts"] {
                assert!(
                    cfg[key].as_array().is_none_or(|a| a.is_empty()),
                    "{text}: {key} stayed empty"
                );
            }
        }
        // The same expression with the RIGHT column is taken.
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        g.handle_key(chord('e'), &c, &r);
        g.handle_key(chord('f'), &c, &r);
        typ(&mut g, "state = RUN", &c, &r);
        assert!(matches!(
            g.handle_key(chord_key(KeyCode::Enter), &c, &r),
            GridEvent::ConfigChanged(_)
        ));
    }

    /// **A rule the grid cannot read is addressed WHERE IT IS DRAWN.**
    ///
    /// Kept verbatim, an unreadable rule does not appear in the parsed vector
    /// `delete_at` indexes — but the editor drew the STORED array, where it
    /// takes a row of its own. On the config below, `d` on the first row
    /// removed `side eq long` (parsed index 0) while the marker sat on the
    /// broken rule, and then rewrote the file: the rule the operator tried to
    /// delete was still there and the one they were using was gone.
    ///
    /// One list now — `rule_values` — drawn, counted and deleted from.
    #[test]
    fn an_unreadable_rule_is_deleted_where_it_is_drawn() {
        use serde_json::json;
        let cfg: BTreeMap<String, Value> = [(
            "filters".to_string(),
            json!([
                { "col": "state", "op": "nope", "value": "RUN" },
                { "col": "side", "op": "eq", "value": "long" },
            ]),
        )]
        .into_iter()
        .collect();
        let mut g = Grid::from_config(&cfg);
        // EDIT ORDER: what it understands, then what it kept.
        let drawn = g.rule_values(EditSection::Filter);
        assert_eq!(drawn.len(), 2, "both rules are on the tab: {drawn:?}");
        assert_eq!(drawn[0]["col"], "side");
        assert_eq!(drawn[1]["op"], "nope");

        // `d` on row 0 takes the rule drawn on row 0.
        assert!(g.delete_at(EditSection::Filter, 0));
        let left = g.rule_values(EditSection::Filter);
        assert_eq!(left.len(), 1);
        assert_eq!(
            left[0]["op"], "nope",
            "the working rule went and the unreadable one stayed: {left:?}"
        );

        // And the unreadable one is deletable in its turn — otherwise a rule
        // this build cannot read could never be taken off the pane.
        assert!(g.delete_at(EditSection::Filter, 0));
        assert!(g.rule_values(EditSection::Filter).is_empty());
        // Gone from the file too, not merely from the parsed half.
        let out = g.config_json();
        assert_eq!(out["filters"].as_array().map(Vec::len), Some(0));
    }

    /// A rule the grid cannot read is kept, not quietly deleted.
    ///
    /// The loss took two steps: load dropped the unreadable element, and the
    /// next unrelated edit re-emitted the array without it and overwrote
    /// `tree.json`. An operator lost a rule by toggling a column.
    #[test]
    fn an_unreadable_rule_survives_load_and_the_next_edit() {
        let cfg: BTreeMap<String, Value> = [
            (
                "alerts".to_string(),
                serde_json::json!([
                    { "col": "state", "op": "eq", "value": "STOP", "severity": "high" },
                    { "col": "state", "op": "wat", "value": "STOP" },
                ]),
            ),
            (
                "filters".to_string(),
                serde_json::json!([{ "col": "state", "op": "nope", "value": "RUN" }]),
            ),
        ]
        .into_iter()
        .collect();
        let mut g = Grid::from_config(&cfg);
        // The operator is told, once per unreadable rule.
        let notices = g.take_notices();
        assert_eq!(notices.len(), 2, "one notice per bad rule: {notices:?}");
        assert!(notices.iter().all(|n| n.message.contains("INACTIVE")));

        // An unrelated edit (toggle a column) re-emits the config…
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"])]);
        g.handle_key(chord('e'), &c, &r);
        let ev = g.handle_key(chord(' '), &c, &r);
        let cfg = match ev {
            GridEvent::ConfigChanged(cfg) => cfg,
            other => panic!("expected ConfigChanged, got {other:?}"),
        };
        // …carrying BOTH rules it could read and the ones it could not.
        let alerts = cfg["alerts"].as_array().expect("alerts");
        assert_eq!(alerts.len(), 2, "the unreadable alert is still there");
        assert!(
            alerts.iter().any(|a| a["op"] == "wat"),
            "verbatim: {alerts:?}"
        );
        let filters = cfg["filters"].as_array().expect("filters");
        assert_eq!(filters.len(), 1, "the unreadable filter survives too");
    }

    /// An UNKNOWN tone is not a rule — it is refused, kept verbatim, and said.
    ///
    /// Regression: `parse_tone` fell back to `Tone::Text` and each caller had to
    /// remember to test for it. The `h` prompt did; the CONFIG reader for the
    /// same rules did not. So `tone = "green"` parsed, was never routed to
    /// `unparsed`, raised no notice, and toned its rows `Text` — which STRIPS the
    /// tone the host gave them, so the rule did the visible opposite of what it
    /// said. The next unrelated edit then rewrote it as `tone = "text"` and the
    /// operator's word was gone from the file.
    #[test]
    fn an_unknown_tone_is_refused_rather_than_silently_becoming_none() {
        let cfg: BTreeMap<String, Value> = [(
            "highlights".to_string(),
            serde_json::json!([
                { "col": "state", "op": "eq", "value": "RUN", "tone": "green", "target": "row" },
                { "col": "state", "op": "eq", "value": "STOP", "tone": "danger" },
            ]),
        )]
        .into_iter()
        .collect();
        let mut g = Grid::from_config(&cfg);

        // Said, once, naming the rule.
        let notices = g.take_notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].message.contains("green"), "{notices:?}");

        // The readable one is active and the unreadable one is NOT — a rule
        // that strips a host's tone is worse than one that does nothing.
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bo", "STOP"])]);
        assert_eq!(
            g.highlight_for(&c[1], &r[0], &c),
            None,
            "no tone from `green`"
        );
        assert_eq!(g.highlight_for(&c[1], &r[1], &c), Some(Tone::Danger));

        // And it is kept VERBATIM: a rewrite must not delete or reword what the
        // operator typed.
        let cfg = g.config_json();
        let hl = cfg["highlights"].as_array().expect("highlights");
        assert_eq!(hl.len(), 2, "{hl:?}");
        assert!(
            hl.iter().any(|h| h["tone"] == "green"),
            "the word survives: {hl:?}"
        );

        // The `h` prompt refuses the same word, so both readers agree.
        assert!(parse_highlight_expr("state eq RUN green").is_none());
        assert!(parse_highlight_expr("state eq RUN danger").is_some());
    }

    /// A notice is delivered ONCE, not once per rebuild.
    ///
    /// Regression: `from_config` regenerates the notices and the app rebuilds
    /// the widget on every config change, while `adopt_interaction` deliberately
    /// did not carry them. One unreadable rule therefore re-raised its notice on
    /// every keystroke in the config editor — and each one is a blocking
    /// notifier round trip on the event-loop thread.
    #[test]
    fn a_config_notice_is_delivered_once_across_a_rebuild() {
        let cfg: BTreeMap<String, Value> = [(
            "filters".to_string(),
            serde_json::json!([{ "col": "state", "op": "nope", "value": "RUN" }]),
        )]
        .into_iter()
        .collect();
        let mut g = Grid::from_config(&cfg);
        assert_eq!(g.take_notices().len(), 1, "said the first time");

        // Five rebuilds, as five config edits would produce.
        for i in 0..5 {
            let mut next = Grid::from_config(&cfg);
            next.adopt_interaction(&g);
            g = next;
            assert!(
                g.take_notices().is_empty(),
                "rebuild {i} re-raised a notice the operator has already read"
            );
        }

        // A DIFFERENT problem is still news.
        let mut worse = cfg.clone();
        worse.insert(
            "alerts".to_string(),
            serde_json::json!([{ "col": "state", "op": "wat", "value": "STOP" }]),
        );
        let mut next = Grid::from_config(&worse);
        next.adopt_interaction(&g);
        let notices = next.take_notices();
        assert_eq!(notices.len(), 1, "the new one is said: {notices:?}");
        assert!(notices[0].message.contains("alerts"), "{notices:?}");
    }

    /// `Enter` acts on the column the header MARKS, even right after the
    /// visible set shrank under the cursor.
    ///
    /// Regression: `render` drew the mark at `col.min(len-1)` and the `Enter`
    /// arm read `col` raw. `col` is re-clamped only in `clamp`, which the
    /// edit-mode branches return before reaching — so hiding the last column
    /// from the editor left `col` one past the end. The header marked the new
    /// last column; `cols.get(col)` was `None`, the arm fell through, and the
    /// grid returned `Ignored`: no action menu, and the key went on to the host
    /// widget instead. The next key repaired the index, so pressing `Enter`
    /// again worked and nothing on screen ever explained the first press.
    #[test]
    fn enter_acts_on_the_column_the_header_marks_after_one_is_hidden() {
        let c = cols(&["a", "b", "c", "d", "e"]);
        let r = rows(&[("r1", &["1", "2", "3", "4", "5"])]);
        let cfg: BTreeMap<String, Value> = [(
            "actions".to_string(),
            serde_json::json!([{"id": "open", "label": "Open", "event": "row.open"}]),
        )]
        .into_iter()
        .collect();
        let mut g = Grid::from_config(&cfg);
        g.set_area(80, 10);

        // Onto the last column: the mark is on the COLUMN axis, at index 4.
        for _ in 0..4 {
            assert_eq!(g.handle_key(chord('l'), &c, &r), GridEvent::Consumed);
        }

        // Edit the pane and hide that very column — five `j` would land on it,
        // four leaves the editor cursor on `e`, the fifth column.
        assert_eq!(g.handle_key(chord('e'), &c, &r), GridEvent::Consumed);
        for _ in 0..4 {
            assert_eq!(g.handle_key(chord('j'), &c, &r), GridEvent::Consumed);
        }
        assert!(
            matches!(
                g.handle_key(chord(' '), &c, &r),
                GridEvent::ConfigChanged(_)
            ),
            "space hides the column under the editor cursor"
        );
        assert_eq!(g.visible_columns(&c).len(), 4, "one fewer column is drawn");
        // Back to normal mode — the branch that also returns without clamping.
        assert_eq!(
            g.handle_key(
                Chord {
                    code: KeyCode::Esc,
                    ctrl: false,
                    alt: false
                },
                &c,
                &r
            ),
            GridEvent::Consumed
        );

        // What the operator SEES marked: the one header that is not muted.
        let drawn = g.render(&c, &r);
        let header = &drawn[0];
        let marked: Vec<&str> = header
            .cells
            .iter()
            .filter(|cell| cell.tone != Tone::Muted)
            .map(|cell| cell.text.as_str())
            .collect();
        assert_eq!(
            marked,
            vec!["D"],
            "the header marks the last visible column"
        );

        // And what `Enter` acts on is that same column — not nothing.
        assert_eq!(
            g.handle_key(
                Chord {
                    code: KeyCode::Enter,
                    ctrl: false,
                    alt: false
                },
                &c,
                &r
            ),
            GridEvent::Act {
                keys: Vec::new(),
                column: Some("d".to_string()),
            },
            "the marked column is the column the action menu opens on"
        );
    }

    /// **Every published column-mover steps from where the mark IS.**
    ///
    /// The companion to the test above, and the half it did not cover. `Enter`,
    /// the header mark and the horizontal window were routed through `cur_col`;
    /// the movers themselves still stepped from the raw `self.col`. So from the
    /// state above — cursor parked past the end of a shortened column set — the
    /// first `h` recomputed a value that clamped straight back to where the mark
    /// already was. The arrow key did nothing, and the operator pressed it
    /// twice. Hiding two columns swallowed two presses.
    ///
    /// Driven from the PUBLISHED table rather than a hand-written key list: the
    /// entry that says it moves the column cursor is parsed for the keys it
    /// names, and each one is pressed. A spelling added to that entry is covered
    /// the day it is published, without anyone remembering to add it here.
    #[test]
    fn every_published_column_mover_steps_from_the_clamped_column() {
        let moved = help_keys()
            .iter()
            .find(|(_, what)| what.contains("column cursor"))
            .expect("the grid publishes a column-mover");
        let chords = crate::console::input::keys::parse_label(moved.0)
            .expect("the published label names pressable keys");
        // `h l ← →` — the leftward spellings are what the defect swallowed, and
        // the rightward ones share the arithmetic.
        assert!(chords.len() >= 2, "more than one spelling: {chords:?}");

        for c in chords {
            let cols_ = cols(&["a", "b", "c", "d", "e"]);
            let rows_ = rows(&[("r1", &["1", "2", "3", "4", "5"])]);
            let mut g = Grid::from_config(&BTreeMap::new());
            g.set_area(80, 10);

            // Park the cursor on the last column, then hide it, exactly as the
            // test above does — leaving `self.col` pointing past the end.
            for _ in 0..4 {
                g.handle_key(chord('l'), &cols_, &rows_);
            }
            g.handle_key(chord('e'), &cols_, &rows_);
            for _ in 0..4 {
                g.handle_key(chord('j'), &cols_, &rows_);
            }
            g.handle_key(chord(' '), &cols_, &rows_);
            g.handle_key(
                Chord {
                    code: KeyCode::Esc,
                    ctrl: false,
                    alt: false,
                },
                &cols_,
                &rows_,
            );

            let marked = |g: &Grid| -> String {
                let drawn = g.render(&cols_, &rows_);
                drawn[0]
                    .cells
                    .iter()
                    .filter(|cell| cell.tone != Tone::Muted)
                    .map(|cell| cell.text.clone())
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let before = marked(&g);
            assert_eq!(before, "D", "the mark starts on the last visible column");

            g.handle_key(
                Chord {
                    code: c.code,
                    ctrl: c.ctrl,
                    alt: c.alt,
                },
                &cols_,
                &rows_,
            );
            let after = marked(&g);
            // Left moves off `D`; right is already at the end and stays. Either
            // way the ONE thing that must not happen is a press that clamps back
            // to where it started while claiming to have moved.
            let leftward = matches!(c.code, KeyCode::Char('h') | KeyCode::Left);
            if leftward {
                assert_eq!(
                    after, "C",
                    "{c:?} stepped from the stale index instead of the mark"
                );
            } else {
                assert_eq!(after, "D", "{c:?} at the end stays put");
            }
        }
    }

    /// **The ACTIONS list is everything the pane knows about**, and each entry
    /// can be switched off for this pane alone.
    ///
    /// The editor could only see the widget's OWN `actions` key, so a default
    /// from `actions.toml` was offered on the `Enter` menu and invisible in the
    /// place you would go to change it. An operator could add and could override
    /// by id, but not take one away — the only way to stop offering a default was
    /// to stop shipping it, which is the wrong pane's problem.
    #[test]
    fn every_known_action_is_listed_and_can_be_switched_off() {
        let cfg: BTreeMap<String, Value> = [(
            "actions".to_string(),
            serde_json::json!([{"id": "open", "label": "Open", "event": "row.open"}]),
        )]
        .into_iter()
        .collect();
        let mut g = Grid::from_config(&cfg);
        g.set_default_actions(&[
            super::super::action::Action::parse(&serde_json::json!({"id": "copy"}))
                .expect("an action"),
            super::super::action::Action::parse(&serde_json::json!({"id": "export"}))
                .expect("an action"),
        ]);

        // Everything, own first then the defaults it did not name — and all on.
        let listed: Vec<(String, bool)> = g
            .all_actions()
            .into_iter()
            .map(|(a, on)| (a.id, on))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("open".to_string(), true),
                ("copy".to_string(), true),
                ("export".to_string(), true)
            ]
        );
        assert_eq!(g.menu_actions().len(), 3, "and the menu offers all three");

        // Switch the middle one off — a DEFAULT, which is the case that was
        // impossible.
        assert!(g.toggle_action(1));
        assert_eq!(
            g.all_actions()
                .into_iter()
                .map(|(a, on)| (a.id, on))
                .collect::<Vec<_>>(),
            vec![
                ("open".to_string(), true),
                ("copy".to_string(), false),
                ("export".to_string(), true)
            ],
            "still LISTED, just off — an action you cannot see is one you cannot \
             switch back on"
        );
        assert_eq!(
            g.menu_actions()
                .into_iter()
                .map(|a| a.id)
                .collect::<Vec<_>>(),
            vec!["open".to_string(), "export".to_string()],
            "and the menu stops offering it"
        );

        // It persists with the PANE, and comes back.
        let saved = g.config_json();
        assert_eq!(saved["actions_off"], serde_json::json!(["copy"]));
        let map: BTreeMap<String, Value> = saved
            .as_object()
            .expect("an object")
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut back = Grid::from_config(&map);
        back.set_default_actions(&[super::super::action::Action::parse(
            &serde_json::json!({"id": "copy"}),
        )
        .expect("an action")]);
        assert!(
            back.menu_actions().iter().all(|a| a.id != "copy"),
            "still off after a reload"
        );

        // And toggling again puts it back — a switch, not a delete.
        assert!(back.toggle_action(1));
        assert!(back.menu_actions().iter().any(|a| a.id == "copy"));
    }

    /// An alert written without a severity used to be dropped by the very line
    /// meant to give it one: the default was `warn`, which the validator
    /// rejected, so `unwrap_or("warn")?` could only ever return `None`. And
    /// `warn` is the word the HIGHLIGHT grammar teaches, so operators typed it.
    #[test]
    fn an_alert_takes_a_default_severity_and_warn_means_mid() {
        let cfg: BTreeMap<String, Value> = [(
            "alerts".to_string(),
            serde_json::json!([
                { "col": "state", "op": "eq", "value": "STOP" },
                { "col": "state", "op": "eq", "value": "HALT", "severity": "warn" },
            ]),
        )]
        .into_iter()
        .collect();
        let g = Grid::from_config(&cfg);
        let alerts = g.config_json()["alerts"].as_array().cloned().unwrap();
        assert_eq!(alerts.len(), 2, "neither was dropped: {alerts:?}");
        assert_eq!(alerts[0]["severity"], "mid", "the default validates");
        assert_eq!(alerts[1]["severity"], "mid", "warn normalises to mid");
        // And the typed grammar accepts it too.
        assert_eq!(valid_severity("warn"), Some("mid"));
        assert_eq!(valid_severity("nonsense"), None);
    }

    #[test]
    fn edit_reorder_moves_a_column() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state", "pnl"]);
        let r = rows(&[("a", &["A", "RUN", "1"])]);
        g.handle_key(chord('e'), &c, &r); // edit; cursor on the first column (name)
                                          // `]` moves `name` later (after `state`).
        match g.handle_key(chord_key(KeyCode::Char(']')), &c, &r) {
            GridEvent::ConfigChanged(cfg) => {
                let order: Vec<&str> = cfg["columns"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                assert_eq!(order, vec!["state", "name", "pnl"]);
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
        // The table header now reflects the new order.
        g.handle_key(chord_key(KeyCode::Enter), &c, &r); // exit edit
        let out = g.render(&c, &r);
        assert_eq!(out[0].cells[0].text, "STATE");
        assert_eq!(out[0].cells[1].text, "NAME");
    }

    #[test]
    fn edit_delete_removes_a_rule() {
        let cfg: BTreeMap<String, Value> = serde_json::from_value(serde_json::json!({
            "filters": [ {"col":"state","op":"eq","value":"RUN"} ]
        }))
        .unwrap();
        let mut g = Grid::from_config(&cfg);
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        g.handle_key(chord('e'), &c, &r); // edit
                                          // Items: Col(0), Col(1), Filter(0). Move to the filter (2 downs) and delete.
        g.handle_key(chord('j'), &c, &r);
        g.handle_key(chord('j'), &c, &r);
        let ev = g.handle_key(chord('d'), &c, &r);
        match ev {
            GridEvent::ConfigChanged(cfg) => {
                assert!(cfg["filters"].as_array().unwrap().is_empty());
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
    }

    #[test]
    fn scroll_moves_the_cursor_and_clamps() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[
            ("a", &["A"]),
            ("b", &["B"]),
            ("c", &["C"]),
            ("d", &["D"]),
            ("e", &["E"]),
        ]);
        // Scroll down a notch (3 rows).
        assert!(g.scroll(false, &c, &r));
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("d"));
        // Down again clamps to the last.
        assert!(g.scroll(false, &c, &r));
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("e"));
        // At the bottom, no further move.
        assert!(!g.scroll(false, &c, &r));
        // Scroll up.
        assert!(g.scroll(true, &c, &r));
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("b"));
    }

    #[test]
    fn click_row_maps_content_y_to_a_row() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[("a", &["A"]), ("b", &["B"]), ("c", &["C"])]);
        // Layout: dy 0 = header, dy 1 = row a, dy 2 = row b, dy 3 = row c.
        assert!(!g.click_row(0, &c, &r), "header click is a no-op");
        assert!(g.click_row(3, &c, &r), "third data row");
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("c"));
        assert!(g.click_row(1, &c, &r), "back to the first data row");
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("a"));
        // A click past the last row clamps to the last.
        assert!(g.click_row(9, &c, &r));
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("c"));
    }

    /// The config editor stays open while a rule is being typed, and that is
    /// held up by the label's `?`.
    ///
    /// The editor is DERIVED from the focused widget's mode label, and the
    /// label doubles as the prompt's display text. `chrome_means_editing`
    /// bridges the two by recognising the suffix — so a rule kind whose label
    /// lacked it would make the editor vanish the moment that prompt opened and
    /// the operator would type a rule blind, which is exactly the bug that
    /// function exists to prevent.
    ///
    /// One truth in two places, held by a convention. Until a widget can simply
    /// SAY it is editing, this is what stops the convention being forgotten.
    /// The ACTIONS prompt builds an action, defaults the parts it was not
    /// given, and refuses a duplicate id.
    #[test]
    fn the_action_prompt_builds_and_refuses_a_duplicate() {
        let c = cols(&["state"]);
        let mut g = Grid::from_config(&BTreeMap::new());

        // `id` alone is a whole action.
        assert!(g.commit_rule(RuleKind::Action, "export", &c).is_ok());
        assert_eq!(g.actions().len(), 1);
        assert_eq!(g.actions()[0].label(), "export");
        assert_eq!(g.actions()[0].event(), "export");

        // The tail is the LABEL, because a label is the part that wants spaces.
        assert!(g
            .commit_rule(RuleKind::Action, "open row.open Open in browser", &c)
            .is_ok());
        let a = &g.actions()[1];
        assert_eq!(
            (a.id.as_str(), a.event(), a.label()),
            ("open", "row.open", "Open in browser")
        );

        // A second `open` would put two entries in the menu the operator
        // cannot tell apart.
        let err = g
            .commit_rule(RuleKind::Action, "open something.else", &c)
            .expect_err("refused");
        assert!(err.contains("already has an action"), "{err}");
        assert_eq!(g.actions().len(), 2, "and nothing was added");

        // Nothing at all is not an action, and the refusal shows the grammar.
        let err = g
            .commit_rule(RuleKind::Action, "   ", &c)
            .expect_err("refused");
        assert!(
            err.contains("id"),
            "the grammar, not just a rejection: {err}"
        );
    }

    /// An action survives the round trip through the grid's config, and the
    /// short form stays short.
    #[test]
    fn actions_round_trip_through_the_grid_config() {
        let c = cols(&["state"]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.commit_rule(RuleKind::Action, "export", &c).expect("ok");
        g.commit_rule(RuleKind::Action, "open row.open Open it", &c)
            .expect("ok");

        let cfg = g.config_json();
        let arr = cfg
            .get("actions")
            .and_then(Value::as_array)
            .expect("actions");
        assert_eq!(arr.len(), 2);
        assert_eq!(
            arr[0],
            serde_json::json!({"id": "export"}),
            "short stays short"
        );

        let back = Grid::from_config(&BTreeMap::from([(
            "actions".to_string(),
            cfg["actions"].clone(),
        )]));
        assert_eq!(back.actions().len(), 2, "read back");
        assert_eq!(back.actions()[1].event(), "row.open");
    }

    #[test]
    fn every_rule_prompt_keeps_the_config_editor_open() {
        for kind in RuleKind::ALL {
            let label = kind.label();
            assert!(
                label.ends_with(PROMPT_SUFFIX),
                "{kind:?}: {label:?} does not mark itself as a prompt"
            );
            assert!(
                Grid::chrome_means_editing(Some(label)),
                "{kind:?}: opening this prompt would close the editor over it"
            );
            // And the grammar is shown when it will not parse — a rejection
            // with no shape to aim at is a prompt an operator cannot satisfy.
            assert!(!kind.grammar().is_empty(), "{kind:?} has no grammar");
        }
        // Plain edit mode counts; ordinary modes do not, or the editor would be
        // drawn over a widget nobody is configuring.
        assert!(Grid::chrome_means_editing(Some("edit")));
        for other in ["normal", "visual", "search", ""] {
            assert!(!Grid::chrome_means_editing(Some(other)), "{other}");
        }
        assert!(!Grid::chrome_means_editing(None));
    }

    /// `eq` sees the number the operator can SEE, not only the string it was
    /// drawn as.
    ///
    /// A price column renders `60000.00` while declaring `60000`, so
    /// `close eq 60000` matched nothing — the filter disagreed with the
    /// operator's eyes. Text is still tried first, and the numeric attempt uses
    /// the DECLARED value only, so nothing that matched before stops matching.
    #[test]
    fn eq_matches_a_formatted_number_without_losing_a_text_match() {
        let formatted = GridCell::text("60000.00").valued(60_000.0);
        assert!(Op::Eq.test(&formatted, "60000"), "the number as shown");
        assert!(Op::Eq.test(&formatted, "60000.00"), "and as drawn");
        assert!(!Op::Ne.test(&formatted, "60000"));
        assert!(Op::Eq.test(&formatted, " 60000 "), "whitespace is trimmed");
        assert!(!Op::Eq.test(&formatted, "60001"));

        // A percentage, the way the movers board draws one.
        let pct = GridCell::text("+4.65%").valued(4.65);
        assert!(Op::Eq.test(&pct, "4.65"));
        assert!(Op::Eq.test(&pct, "+4.65%"), "the text still matches too");

        // TEXT FIRST, so a float that does not compare equal to its own
        // rendering keeps the match it had. `0.1 + 0.2` is the standard example.
        let lossy = GridCell::text("0.30").valued(0.1 + 0.2);
        assert!(
            Op::Eq.test(&lossy, "0.30"),
            "the text match survives the float"
        );

        // A word is still a word: `state = RUNNING` means the word, and a cell
        // with no declared value is never widened into a number.
        let word = GridCell::text("RUNNING");
        assert!(Op::Eq.test(&word, "RUNNING"));
        assert!(
            !Op::Eq.test(&word, "running"),
            "eq is exact; contains is not"
        );
        assert!(Op::Contains.test(&word, "runn"));

        // An identifier is not widened either: parsing the cell's TEXT would
        // have made `007` equal `7`, which is not what filtering an id means.
        let id = GridCell::text("007");
        assert!(!Op::Eq.test(&id, "7"), "an id is not a number");
        assert!(Op::Eq.test(&id, "007"));
        assert!(Op::Ne.test(&id, "7"));
    }

    /// A poll cannot raise an unbounded number of alerts.
    ///
    /// Each one becomes a `Request::Alert`, and the runtime answers each with a
    /// POST it BLOCKS on, on the event-loop thread. The count is a property of
    /// the DATA — one rule against a source returning twenty thousand matching
    /// rows raised twenty thousand blocking round trips, and the console stopped
    /// redrawing until they finished or timed out.
    #[test]
    fn a_flood_of_matching_rows_is_capped_and_summarised() {
        let cfg: BTreeMap<String, Value> = serde_json::from_value(serde_json::json!({
            "alerts": [{"col":"state","op":"eq","value":"STOP","severity":"low","message":"halt"},
                       {"col":"state","op":"eq","value":"STOP","severity":"critical","message":"boom"}]
        }))
        .expect("config");
        let mut g = Grid::from_config(&cfg);
        let c = cols(&["name", "state"]);
        let many: Vec<(String, Vec<String>)> = (0..500)
            .map(|i| (format!("r{i}"), vec![format!("n{i}"), "STOP".to_string()]))
            .collect();
        let data: Vec<GridRow> = many
            .iter()
            .map(|(k, cells)| GridRow {
                key: k.clone(),
                cells: cells.iter().map(GridCell::text).collect(),
            })
            .collect();

        let fired = g.poll_alerts(&c, &data);
        assert_eq!(
            fired.len(),
            MAX_ALERTS_PER_POLL + 1,
            "capped, plus the line saying so"
        );
        let summary = fired.last().expect("a summary");
        assert!(
            summary.message.contains("more rows matched"),
            "the cap is never silent: {summary:?}"
        );
        assert!(
            summary.row.is_empty(),
            "it is about the rules, not a record"
        );
        // The loudest severity among what was held back, so a single critical
        // cannot be lost inside a flood of low ones.
        assert_eq!(summary.severity, "critical", "{summary:?}");

        // Everything that matched is still recorded as FIRED, so the next poll
        // does not raise the same flood again — the cap bounds the reporting,
        // not the re-arm.
        assert!(
            g.poll_alerts(&c, &data).is_empty(),
            "a second poll of the same data is quiet"
        );
    }

    #[test]
    fn poll_alerts_fires_once_per_crossing_and_rearms() {
        let cfg: BTreeMap<String, Value> = serde_json::from_value(serde_json::json!({
            "alerts": [ {"col":"state","op":"eq","value":"STOP","severity":"high","message":"halt"} ]
        }))
        .unwrap();
        let mut g = Grid::from_config(&cfg);
        let c = cols(&["name", "state"]);
        let stopped = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        // First crossing fires once.
        let fired = g.poll_alerts(&c, &stopped);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].severity, "high");
        assert_eq!(fired[0].message, "halt");
        assert_eq!(fired[0].row, "b");
        // Still matching → no re-fire.
        assert!(g.poll_alerts(&c, &stopped).is_empty());
        // Row stops matching → alert re-arms.
        let running = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "RUN"])]);
        assert!(g.poll_alerts(&c, &running).is_empty());
        // …and fires again on the next crossing.
        assert_eq!(g.poll_alerts(&c, &stopped).len(), 1);
    }

    #[test]
    fn visual_escape_clears_selection() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[("a", &["A"]), ("b", &["B"])]);
        g.handle_key(chord('v'), &c, &r);
        g.handle_key(chord('j'), &c, &r);
        assert_eq!(
            g.handle_key(chord_key(KeyCode::Esc), &c, &r),
            GridEvent::Consumed
        );
        assert_eq!(g.mode_str(), "normal");
        // Nothing selected now → a plain render, no Selected tone.
        let out = g.render(&c, &r);
        assert!(out
            .iter()
            .all(|row| row.cells.iter().all(|c| c.tone != Tone::Selected)));
    }

    /// **The edit cursor and the row the editor MARKS are the same row.**
    ///
    /// `edit_selection` counted the pane's OWN actions while `edit_items` built
    /// a row per MERGED action, so any default from `actions.toml` — the normal
    /// case — put the two out of step: `Space` toggled the right action while
    /// the config editor drew its marker on a different section entirely.
    #[test]
    fn the_edit_cursor_and_the_marked_row_agree_once_defaults_exist() {
        let c = cols(&["n"]);
        let r: Vec<GridRow> = (0..3)
            .map(|i| GridRow {
                key: i.to_string(),
                cells: vec![GridCell::text(format!("row{i}"))],
            })
            .collect();
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 20);
        // No actions of its OWN, two inherited defaults — the state a pane is
        // in on any console with an `actions.toml`.
        let defaults = [
            super::super::action::Action {
                id: "open".into(),
                label: None,
                event: None,
            },
            super::super::action::Action {
                id: "copy".into(),
                label: None,
                event: None,
            },
        ];
        g.set_default_actions(&defaults);
        assert!(g.actions.is_empty(), "none of its own");
        assert_eq!(g.all_actions().len(), 2, "two merged");

        g.handle_key(chord('e'), &c, &r); // edit mode
        let items = g.edit_items(&c);
        // Walk to the LAST row `edit_items` offers.
        for _ in 0..items.len() {
            g.handle_key(chord('j'), &c, &r);
        }
        let (section, i) = g.edit_selection().expect("in edit mode");
        let last = items.last().copied().expect("a last item");
        assert!(
            matches!((last, section), (EditItem::Action(a), EditSection::Action) if a == i),
            "the cursor is on the last ACTION and the editor marks that same \
             row — got {section:?}/{i} with {} items",
            items.len()
        );
    }
}
